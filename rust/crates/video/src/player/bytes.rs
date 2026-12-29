//! A read-only `IStream` over a shared buffer, so an attachment held in memory is played
//! without a temporary file or a second copy.

use std::sync::{Arc, Mutex, PoisonError};
use windows::Win32::Foundation::{
    E_NOTIMPL, E_POINTER, S_OK, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION,
};
use windows::Win32::System::Com::{
    ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC, STGTY_STREAM,
    STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::core::{HRESULT, Ref};
use windows_core::implement;

#[implement(IStream)]
pub(crate) struct Memory {
    data: Arc<[u8]>,
    at: Mutex<u64>,
}

impl Memory {
    pub fn stream(data: Arc<[u8]>) -> IStream {
        Memory {
            data,
            at: Mutex::new(0),
        }
        .into()
    }
}

impl ISequentialStream_Impl for Memory_Impl {
    fn Read(&self, target: *mut core::ffi::c_void, count: u32, read: *mut u32) -> HRESULT {
        if target.is_null() {
            return E_POINTER;
        }
        let mut at = self.at.lock().unwrap_or_else(PoisonError::into_inner);
        let start = usize::try_from(*at)
            .unwrap_or(usize::MAX)
            .min(self.data.len());
        let length = (count as usize).min(self.data.len() - start);
        // SAFETY: the caller provides `count` writable bytes and `length <= count`; the
        // source range was clamped to the buffer.
        unsafe {
            std::ptr::copy_nonoverlapping(self.data[start..].as_ptr(), target.cast(), length);
            if !read.is_null() {
                *read = length as u32;
            }
        }
        *at += length as u64;
        S_OK
    }

    fn Write(&self, _: *const core::ffi::c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for Memory_Impl {
    fn Seek(
        &self,
        offset: i64,
        origin: STREAM_SEEK,
        position: *mut u64,
    ) -> windows::core::Result<()> {
        let mut at = self.at.lock().unwrap_or_else(PoisonError::into_inner);
        let base = match origin {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => *at,
            STREAM_SEEK_END => self.data.len() as u64,
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        *at = base
            .checked_add_signed(offset)
            .ok_or_else(|| windows::core::Error::from(STG_E_INVALIDFUNCTION))?;
        if !position.is_null() {
            // SAFETY: an optional out-parameter from the caller.
            unsafe { *position = *at };
        }
        Ok(())
    }

    fn SetSize(&self, _: u64) -> windows::core::Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(
        &self,
        _: Ref<IStream>,
        _: u64,
        _: *mut u64,
        _: *mut u64,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Commit(&self, _: &STGC) -> windows::core::Result<()> {
        Ok(())
    }

    fn Revert(&self) -> windows::core::Result<()> {
        Ok(())
    }

    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, stats: *mut STATSTG, _: &STATFLAG) -> windows::core::Result<()> {
        if stats.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: the caller's structure; no name is returned.
        unsafe {
            stats.write(STATSTG {
                r#type: STGTY_STREAM.0 as u32,
                cbSize: self.data.len() as u64,
                ..Default::default()
            });
        }
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IStream> {
        let at = *self.at.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(Memory {
            data: self.data.clone(),
            at: Mutex::new(at),
        }
        .into())
    }
}
