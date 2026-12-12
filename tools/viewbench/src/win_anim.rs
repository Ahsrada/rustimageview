use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_C_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
    SetConsoleCtrlHandler,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ANIMATIONINFO, SPI_GETANIMATION, SPI_GETCLIENTAREAANIMATION, SPI_SETANIMATION,
    SPI_SETCLIENTAREAANIMATION, SPIF_SENDCHANGE, SystemParametersInfoW,
};
use windows::core::BOOL;

#[derive(Debug, Clone, Copy)]
struct SavedAnim {
    min_animate: i32,
    client_area_anim: bool,
}

static SAVED: OnceLock<Mutex<Option<SavedAnim>>> = OnceLock::new();
static CANCELLED: AtomicBool = AtomicBool::new(false);

fn saved_slot() -> &'static Mutex<Option<SavedAnim>> {
    SAVED.get_or_init(|| Mutex::new(None))
}

pub fn is_cancelled() -> bool {
    CANCELLED.load(Ordering::SeqCst)
}

unsafe extern "system" fn ctrl_handler(ctrl_type: u32) -> BOOL {
    match ctrl_type {
        CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT
        | CTRL_SHUTDOWN_EVENT => {
            CANCELLED.store(true, Ordering::SeqCst);
            restore_animations();
            BOOL::from(ctrl_type == CTRL_C_EVENT || ctrl_type == CTRL_BREAK_EVENT)
        }
        _ => BOOL::from(false),
    }
}

fn read_current_anim() -> Result<SavedAnim, String> {
    let mut anim = ANIMATIONINFO {
        cbSize: size_of::<ANIMATIONINFO>() as u32,
        iMinAnimate: 0,
    };
    unsafe {
        SystemParametersInfoW(
            SPI_GETANIMATION,
            size_of::<ANIMATIONINFO>() as u32,
            Some(&mut anim as *mut ANIMATIONINFO as *mut c_void),
            Default::default(),
        )
        .map_err(|e| format!("SPI_GETANIMATION failed: {e}"))?;
    }

    let mut client_anim = BOOL::from(true);
    unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut client_anim as *mut BOOL as *mut c_void),
            Default::default(),
        )
        .map_err(|e| format!("SPI_GETCLIENTAREAANIMATION failed: {e}"))?;
    }

    Ok(SavedAnim {
        min_animate: anim.iMinAnimate,
        client_area_anim: client_anim.as_bool(),
    })
}

fn apply_anim(min_animate: i32, client_area_anim: bool) -> Result<(), String> {
    let mut anim = ANIMATIONINFO {
        cbSize: size_of::<ANIMATIONINFO>() as u32,
        iMinAnimate: min_animate,
    };
    unsafe {
        SystemParametersInfoW(
            SPI_SETANIMATION,
            size_of::<ANIMATIONINFO>() as u32,
            Some(&mut anim as *mut ANIMATIONINFO as *mut c_void),
            SPIF_SENDCHANGE,
        )
        .map_err(|e| format!("SPI_SETANIMATION failed: {e}"))?;

        let pv = if client_area_anim { 1usize } else { 0usize } as *mut c_void;
        SystemParametersInfoW(SPI_SETCLIENTAREAANIMATION, 0, Some(pv), SPIF_SENDCHANGE)
            .map_err(|e| format!("SPI_SETCLIENTAREAANIMATION failed: {e}"))?;
    }
    Ok(())
}

pub fn restore_animations() {
    let saved = saved_slot().lock().ok().and_then(|mut g| g.take());
    if let Some(orig) = saved
        && let Err(e) = apply_anim(orig.min_animate, orig.client_area_anim)
    {
        eprintln!("warning: failed to restore window animation settings: {e}");
    }
}

pub struct AnimGuard {
    _private: (),
}

impl AnimGuard {
    pub fn disable_for_benchmark() -> Result<Self, String> {
        let orig = read_current_anim()?;
        {
            let mut slot = saved_slot().lock().map_err(|_| "animation mutex poisoned")?;
            *slot = Some(orig);
        }

        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_animations();
            prev_hook(info);
        }));

        unsafe {
            let _ = SetConsoleCtrlHandler(Some(ctrl_handler), true);
        }

        if let Err(e) = apply_anim(0, false) {
            restore_animations();
            return Err(e);
        }

        Ok(Self { _private: () })
    }
}

impl Drop for AnimGuard {
    fn drop(&mut self) {
        restore_animations();
        unsafe {
            let _ = SetConsoleCtrlHandler(Some(ctrl_handler), false);
        }
    }
}
