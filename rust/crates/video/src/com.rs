//! COM and Media Foundation startup, balanced per thread.

use crate::os_error;
use aaacord_types::media::MediaError;
use std::marker::PhantomData;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_FULL, MFShutdown, MFStartup};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

#[cfg(test)]
thread_local! {
    pub(crate) static LIVE: std::cell::Cell<(i32, i32)> = const { std::cell::Cell::new((0, 0)) };
}

/// Holds COM (and optionally Media Foundation) open on the thread that made it. Declare it
/// after every interface it covers, so they are released first.
pub(crate) struct Apartment {
    com: bool,
    media: bool,
    _thread: PhantomData<*const ()>,
}

impl Apartment {
    pub fn com() -> Result<Self, MediaError> {
        // SAFETY: balanced by CoUninitialize in Drop on the same thread.
        let status = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // A single-threaded apartment is already usable and is not ours to close.
        if status.is_err() && status != RPC_E_CHANGED_MODE {
            return Err(os_error(
                "Windows media services are unavailable.",
                &windows::core::Error::from_hresult(status),
            ));
        }
        let com = status.is_ok();
        #[cfg(test)]
        LIVE.with(|live| {
            let (c, m) = live.get();
            live.set((c + i32::from(com), m));
        });
        Ok(Self {
            com,
            media: false,
            _thread: PhantomData,
        })
    }

    pub fn media() -> Result<Self, MediaError> {
        let mut apartment = Self::com()?;
        // SAFETY: Media Foundation counts startups; Drop shuts down exactly this one.
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }
            .map_err(|e| os_error("Media Foundation is unavailable.", &e))?;
        apartment.media = true;
        #[cfg(test)]
        LIVE.with(|live| {
            let (c, m) = live.get();
            live.set((c, m + 1));
        });
        Ok(apartment)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: each call pairs with the successful startup recorded in the flags.
        unsafe {
            if self.media {
                let _ = MFShutdown();
            }
            if self.com {
                CoUninitialize();
            }
        }
        #[cfg(test)]
        LIVE.with(|live| {
            let (c, m) = live.get();
            live.set((c - i32::from(self.com), m - i32::from(self.media)));
        });
    }
}
