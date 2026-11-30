//! Joining voice channels from the channel list on a double click, for
//! `phoenix.ui.joinVoiceOnDoubleClick`.
//!
//! The channel row's click listener selects the row and opens or joins its
//! channel. While a plugin holds it, a single left click on a voice or stage
//! channel's row is dropped before it, and the second click of a double click
//! goes through. A `gpui::ClickEvent` from the mouse opens with the press's
//! `MouseDownEvent`.

use std::{
   collections::HashMap,
   ffi::c_void,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicUsize,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::store::{
   self,
   Cell,
};
use phoenix_sigs::locate::channel;

use crate::double_click::{
   BUTTON,
   CLICK_COUNT,
   LEFT,
};

/// `fn(&self, &ClickEvent, &mut Window, &mut App)`.
type ListenerFn = unsafe extern "C" fn(*const u8, *const u8, *mut c_void, *mut c_void);

/// Discord's `GUILD_VOICE` and `GUILD_STAGE_VOICE` channel types.
const VOICE_TYPES: [i64; 2] = [2, 13];

static LISTENER: OnceLock<ListenerFn> = OnceLock::new();
static CHANNEL: AtomicUsize = AtomicUsize::new(0);
static READY: AtomicBool = AtomicBool::new(false);
/// Plugins holding voice joins to a double click.
static HOLDERS: Mutex<usize> = Mutex::new(0);
static HELD: AtomicBool = AtomicBool::new(false);
/// Whether each channel looked up joins voice.
static VOICE: Mutex<Option<HashMap<u64, bool>>> = Mutex::new(None);

/// Hooks the channel row's click listener from [`crate::prepare`], before
/// Discord's threads run.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   if !crate::X86_CODE {
      log::warn!("voice click: not located on arm64, a click still joins");
      return;
   }
   let found = match crate::located::get("channel::channel_click", || channel::channel_click(ix)) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("voice click: {err}, a click still joins");
         return;
      },
   };
   CHANNEL.store(found.channel, Ordering::Relaxed);
   // SAFETY: runs before Discord's threads, and `click` has the listener's
   // ABI.
   let Some(original) = (unsafe {
      crate::hook::<ListenerFn>(
         image,
         found.listener,
         click as *const () as usize,
         "voice click",
      )
   }) else {
      return;
   };
   let _ = LISTENER.set(original);
   READY.store(true, Ordering::Release);
   log::info!("voice click: hooked @ {:#x}", found.listener);
}

/// Holds voice joins to a double click until the matching `hold(false)`.
/// False when this build's channel list was not found.
pub fn hold(hold: bool) -> bool {
   if !ready() {
      return false;
   }
   let mut holders = HOLDERS.lock().unwrap_or_else(PoisonError::into_inner);
   *holders = if hold {
      *holders + 1
   } else {
      holders.saturating_sub(1)
   };
   HELD.store(*holders > 0, Ordering::Release);
   true
}

pub fn ready() -> bool {
   READY.load(Ordering::Acquire)
}

extern "C" fn click(listener: *const u8, event: *const u8, window: *mut c_void, cx: *mut c_void) {
   // The jump is written just before `LISTENER` is set, all before Discord
   // runs.
   let original = *LISTENER.wait();
   if HELD.load(Ordering::Acquire) {
      // SAFETY: GPUI passes the live event, and the listener its own `self`,
      // which holds the row's channel at the offset the locator decoded.
      let (count, button, channel) = unsafe {
         (
            event.add(CLICK_COUNT).cast::<u64>().read_unaligned(),
            event.add(BUTTON).read(),
            listener
               .add(CHANNEL.load(Ordering::Relaxed))
               .cast::<u64>()
               .read_unaligned(),
         )
      };
      if button == LEFT && count < 2 && joins_voice(channel) {
         return;
      }
   }
   // SAFETY: the trampoline runs the original with GPUI's arguments.
   unsafe { original(listener, event, window, cx) }
}

/// Whether `channel` is a voice or stage channel in Phoenix's cache. Unknown
/// channels click as usual and are looked up again next time.
fn joins_voice(channel: u64) -> bool {
   let mut known = VOICE.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some(&voice) = known.get_or_insert_default().get(&channel) {
      return voice;
   }
   let Some(voice) = lookup(channel) else {
      return false;
   };
   known.get_or_insert_default().insert(channel, voice);
   voice
}

fn lookup(channel: u64) -> Option<bool> {
   let state = phoenix_runtime::state()?;
   let db = store::database(&state.files_dir()).ok()?;
   // Phoenix keys channels `<guild>:<channel>`, each zero-padded to 20 digits.
   let rows = store::query(
      &db,
      "SELECT json_extract(v, '$.type') AS type FROM channels WHERE k LIKE ?",
      &[format!("%:{channel:020}")],
   )
   .ok()?;
   match rows.first("type")? {
      Cell::Integer(kind) => Some(VOICE_TYPES.contains(kind)),
      _ => None,
   }
}
