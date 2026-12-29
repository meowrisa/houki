//! Raw bindings to the libdave 1.3.0 C API (`include/dave/dave.h`) and the RAII
//! wrappers that own its allocations. Nothing outside [`super`] sees a raw pointer.
//!
//! 1.3 differs from 1.2: recognised users are registered on the session, not passed
//! with each proposal.

use super::DaveError;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::path::Path;
use std::ptr::NonNull;
use std::sync::Arc;

type Handle = *mut c_void;
type LogSink = unsafe extern "C" fn(c_int, *const c_char, c_int, *const c_char);

/// Native diagnostics can contain user ids and key material, so they are dropped unread.
unsafe extern "C" fn discard(_: c_int, _: *const c_char, _: c_int, _: *const c_char) {}

/// Largest buffer accepted from the library.
const MAX_RESPONSE: usize = 4 * 1024 * 1024;

macro_rules! api {
    ($($field:ident = $symbol:literal : fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        pub(crate) struct Api {
            $($field: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
            // Declared last so the function pointers never outlive the module.
            _library: libloading::Library,
        }

        impl Api {
            fn resolve(library: libloading::Library) -> Result<Self, DaveError> {
                // SAFETY: every signature matches dave.h 1.3.0. The pointers are kept
                // beside the library that owns them.
                unsafe {
                    Ok(Self {
                        $($field: *library
                            .get::<unsafe extern "C" fn($($arg),*) $(-> $ret)?>($symbol)
                            .map_err(|_| DaveError::Incompatible)?,)*
                        _library: library,
                    })
                }
            }
        }
    };
}

api! {
    set_log_sink = b"daveSetLogSinkCallback\0": fn(LogSink);
    max_protocol = b"daveMaxSupportedProtocolVersion\0": fn() -> u16;
    free = b"daveFree\0": fn(*mut c_void);
    session_create = b"daveSessionCreate\0": fn(Handle, *const c_char, *const c_void, Handle) -> Handle;
    session_destroy = b"daveSessionDestroy\0": fn(Handle);
    session_init = b"daveSessionInit\0": fn(Handle, u16, u64, *const c_char);
    session_set_external_sender = b"daveSessionSetExternalSender\0": fn(Handle, *const u8, usize);
    session_add_user = b"daveSessionAddRecognizedUser\0": fn(Handle, *const c_char);
    session_remove_user = b"daveSessionRemoveRecognizedUser\0": fn(Handle, *const c_char);
    session_key_package = b"daveSessionGetMarshalledKeyPackage\0": fn(Handle, *mut *mut u8, *mut usize);
    session_authenticator = b"daveSessionGetLastEpochAuthenticator\0": fn(Handle, *mut *mut u8, *mut usize);
    session_proposals = b"daveSessionProcessProposals\0": fn(Handle, *const u8, usize, *mut *mut u8, *mut usize);
    session_commit = b"daveSessionProcessCommit\0": fn(Handle, *const u8, usize) -> Handle;
    commit_failed = b"daveCommitResultIsFailed\0": fn(Handle) -> bool;
    commit_ignored = b"daveCommitResultIsIgnored\0": fn(Handle) -> bool;
    commit_destroy = b"daveCommitResultDestroy\0": fn(Handle);
    session_welcome = b"daveSessionProcessWelcome\0": fn(Handle, *const u8, usize) -> Handle;
    welcome_destroy = b"daveWelcomeResultDestroy\0": fn(Handle);
    session_ratchet = b"daveSessionGetKeyRatchet\0": fn(Handle, *const c_char) -> Handle;
    ratchet_destroy = b"daveKeyRatchetDestroy\0": fn(Handle);
    encryptor_create = b"daveEncryptorCreate\0": fn() -> Handle;
    encryptor_destroy = b"daveEncryptorDestroy\0": fn(Handle);
    encryptor_assign = b"daveEncryptorAssignSsrcToCodec\0": fn(Handle, u32, c_int);
    encryptor_set_ratchet = b"daveEncryptorSetKeyRatchet\0": fn(Handle, Handle);
    encryptor_max = b"daveEncryptorGetMaxCiphertextByteSize\0": fn(Handle, c_int, usize) -> usize;
    encryptor_encrypt = b"daveEncryptorEncrypt\0": fn(Handle, c_int, u32, *const u8, usize, *mut u8, usize, *mut usize) -> c_int;
    decryptor_create = b"daveDecryptorCreate\0": fn() -> Handle;
    decryptor_destroy = b"daveDecryptorDestroy\0": fn(Handle);
    decryptor_transition = b"daveDecryptorTransitionToKeyRatchet\0": fn(Handle, Handle);
    decryptor_decrypt = b"daveDecryptorDecrypt\0": fn(Handle, c_int, *const u8, usize, *mut u8, usize, *mut usize) -> c_int;
}

impl Api {
    /// `path` must be absolute, so the system search order never picks the module.
    pub(crate) fn load(path: &Path) -> Result<Arc<Self>, DaveError> {
        if !path.is_absolute() || !path.is_file() {
            return Err(DaveError::Missing);
        }
        #[cfg(windows)]
        let library = {
            use libloading::os::windows as os;
            // SAFETY: loading runs the DLL's initialisers. The caller chose the path.
            unsafe {
                os::Library::load_with_flags(
                    path,
                    os::LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | os::LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
                )
            }
            .map(libloading::Library::from)
        };
        #[cfg(not(windows))]
        // SAFETY: as above.
        let library = unsafe { libloading::Library::new(path) };
        let api = Self::resolve(library.map_err(|_| DaveError::Missing)?)?;
        // SAFETY: `discard` is a static function with the callback's signature.
        unsafe {
            (api.set_log_sink)(discard);
            if (api.max_protocol)() < 1 {
                return Err(DaveError::Incompatible);
            }
        }
        Ok(Arc::new(api))
    }

    pub(crate) fn max_protocol_version(&self) -> u16 {
        // SAFETY: no arguments, no state.
        unsafe { (self.max_protocol)() }
    }

    /// Copies and frees a buffer the library allocated.
    ///
    /// # Safety
    /// `pointer` is null or came from this library with `length` readable bytes.
    unsafe fn take(&self, pointer: *mut u8, length: usize) -> Result<Vec<u8>, DaveError> {
        if pointer.is_null() {
            return Ok(Vec::new());
        }
        let result = if length > MAX_RESPONSE {
            Err(DaveError::Oversized)
        } else {
            // SAFETY: guaranteed by the caller.
            Ok(unsafe { std::slice::from_raw_parts(pointer, length) }.to_vec())
        };
        // SAFETY: the buffer is ours to free exactly once.
        unsafe { (self.free)(pointer.cast()) };
        result
    }
}

macro_rules! owned {
    ($name:ident, $destroy:ident) => {
        pub(crate) struct $name {
            api: Arc<Api>,
            raw: NonNull<c_void>,
        }

        // SAFETY: libdave handles have no thread affinity. Every call that takes one
        // goes through `&mut self` or `&self` on a value owned by a single thread at
        // a time, and no wrapper is `Sync`.
        unsafe impl Send for $name {}

        impl $name {
            fn wrap(api: &Arc<Api>, raw: Handle) -> Option<Self> {
                NonNull::new(raw).map(|raw| Self {
                    api: api.clone(),
                    raw,
                })
            }
        }

        impl Drop for $name {
            fn drop(&mut self) {
                // SAFETY: `raw` is non-null, owned, and destroyed only here.
                unsafe { (self.api.$destroy)(self.raw.as_ptr()) }
            }
        }
    };
}

owned!(Session, session_destroy);
owned!(Encryptor, encryptor_destroy);
owned!(Decryptor, decryptor_destroy);
owned!(Ratchet, ratchet_destroy);
owned!(CommitResult, commit_destroy);
owned!(WelcomeResult, welcome_destroy);

impl Session {
    /// An ephemeral identity: no auth session id, so no keys are persisted.
    pub(crate) fn new(api: &Arc<Api>) -> Option<Self> {
        // SAFETY: all four arguments are documented as nullable.
        let raw = unsafe {
            (api.session_create)(
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
            )
        };
        Self::wrap(api, raw)
    }

    pub(crate) fn init(&mut self, version: u16, group: u64, self_id: &CStr) {
        // SAFETY: live handle and a NUL-terminated id.
        unsafe { (self.api.session_init)(self.raw.as_ptr(), version, group, self_id.as_ptr()) }
    }

    pub(crate) fn set_external_sender(&mut self, bytes: &[u8]) {
        // SAFETY: the library copies `bytes` during the call.
        unsafe {
            (self.api.session_set_external_sender)(self.raw.as_ptr(), bytes.as_ptr(), bytes.len())
        }
    }

    pub(crate) fn add_user(&mut self, id: &CStr) {
        // SAFETY: live handle and a NUL-terminated id.
        unsafe { (self.api.session_add_user)(self.raw.as_ptr(), id.as_ptr()) }
    }

    pub(crate) fn remove_user(&mut self, id: &CStr) {
        // SAFETY: live handle and a NUL-terminated id.
        unsafe { (self.api.session_remove_user)(self.raw.as_ptr(), id.as_ptr()) }
    }

    pub(crate) fn key_package(&mut self) -> Result<Vec<u8>, DaveError> {
        let (mut pointer, mut length) = (std::ptr::null_mut(), 0);
        // SAFETY: valid out-pointers; the result is freed by `take`.
        unsafe {
            (self.api.session_key_package)(self.raw.as_ptr(), &mut pointer, &mut length);
            self.api.take(pointer, length)
        }
    }

    pub(crate) fn authenticator(&mut self) -> Result<Vec<u8>, DaveError> {
        let (mut pointer, mut length) = (std::ptr::null_mut(), 0);
        // SAFETY: valid out-pointers; the result is freed by `take`.
        unsafe {
            (self.api.session_authenticator)(self.raw.as_ptr(), &mut pointer, &mut length);
            self.api.take(pointer, length)
        }
    }

    pub(crate) fn proposals(&mut self, proposals: &[u8]) -> Result<Vec<u8>, DaveError> {
        let (mut pointer, mut length) = (std::ptr::null_mut(), 0);
        // SAFETY: the input is read during the call; the result is freed by `take`.
        unsafe {
            (self.api.session_proposals)(
                self.raw.as_ptr(),
                proposals.as_ptr(),
                proposals.len(),
                &mut pointer,
                &mut length,
            );
            self.api.take(pointer, length)
        }
    }

    pub(crate) fn commit(&mut self, commit: &[u8]) -> Option<CommitResult> {
        // SAFETY: the input is read during the call; the handle is owned by the wrapper.
        let raw =
            unsafe { (self.api.session_commit)(self.raw.as_ptr(), commit.as_ptr(), commit.len()) };
        CommitResult::wrap(&self.api, raw)
    }

    pub(crate) fn welcome(&mut self, welcome: &[u8]) -> Option<WelcomeResult> {
        // SAFETY: as for `commit`.
        let raw = unsafe {
            (self.api.session_welcome)(self.raw.as_ptr(), welcome.as_ptr(), welcome.len())
        };
        WelcomeResult::wrap(&self.api, raw)
    }

    pub(crate) fn key_ratchet(&mut self, id: &CStr) -> Option<Ratchet> {
        // SAFETY: live handle and a NUL-terminated id.
        let raw = unsafe { (self.api.session_ratchet)(self.raw.as_ptr(), id.as_ptr()) };
        Ratchet::wrap(&self.api, raw)
    }
}

impl CommitResult {
    pub(crate) fn failed(&self) -> bool {
        // SAFETY: live handle.
        unsafe { (self.api.commit_failed)(self.raw.as_ptr()) }
    }

    pub(crate) fn ignored(&self) -> bool {
        // SAFETY: live handle.
        unsafe { (self.api.commit_ignored)(self.raw.as_ptr()) }
    }
}

impl Encryptor {
    pub(crate) fn new(api: &Arc<Api>) -> Option<Self> {
        // SAFETY: no arguments.
        let raw = unsafe { (api.encryptor_create)() };
        Self::wrap(api, raw)
    }

    pub(crate) fn assign(&mut self, ssrc: u32, codec: c_int) {
        // SAFETY: live handle.
        unsafe { (self.api.encryptor_assign)(self.raw.as_ptr(), ssrc, codec) }
    }

    pub(crate) fn set_ratchet(&mut self, ratchet: Option<&Ratchet>) {
        let raw = ratchet.map_or(std::ptr::null_mut(), |r| r.raw.as_ptr());
        // SAFETY: the encryptor does not take ownership; null clears the ratchet.
        unsafe { (self.api.encryptor_set_ratchet)(self.raw.as_ptr(), raw) }
    }

    pub(crate) fn max_ciphertext(&mut self, media: c_int, length: usize) -> usize {
        // SAFETY: live handle.
        unsafe { (self.api.encryptor_max)(self.raw.as_ptr(), media, length) }
    }

    pub(crate) fn encrypt(
        &mut self,
        media: c_int,
        ssrc: u32,
        frame: &[u8],
        out: &mut [u8],
    ) -> Option<usize> {
        let mut written = 0;
        // SAFETY: both buffers are valid for the lengths passed.
        let code = unsafe {
            (self.api.encryptor_encrypt)(
                self.raw.as_ptr(),
                media,
                ssrc,
                frame.as_ptr(),
                frame.len(),
                out.as_mut_ptr(),
                out.len(),
                &mut written,
            )
        };
        (code == 0 && written <= out.len()).then_some(written)
    }
}

impl Decryptor {
    pub(crate) fn new(api: &Arc<Api>) -> Option<Self> {
        // SAFETY: no arguments.
        let raw = unsafe { (api.decryptor_create)() };
        Self::wrap(api, raw)
    }

    pub(crate) fn transition(&mut self, ratchet: &Ratchet) {
        // SAFETY: the decryptor does not take ownership of the ratchet.
        unsafe { (self.api.decryptor_transition)(self.raw.as_ptr(), ratchet.raw.as_ptr()) }
    }

    pub(crate) fn decrypt(&mut self, media: c_int, data: &[u8], out: &mut [u8]) -> Option<usize> {
        let mut written = 0;
        // SAFETY: both buffers are valid for the lengths passed.
        let code = unsafe {
            (self.api.decryptor_decrypt)(
                self.raw.as_ptr(),
                media,
                data.as_ptr(),
                data.len(),
                out.as_mut_ptr(),
                out.len(),
                &mut written,
            )
        };
        (code == 0 && written <= out.len()).then_some(written)
    }
}
