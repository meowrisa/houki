//! GStreamer, loaded the first time something plays, shares or is watched. Houki neither
//! links to it nor needs it to start: without it media reports an error instead.
//!
//! Only this module calls C. A [`Pipeline`] is described in `gst-launch` syntax, and its
//! `appsrc` and `appsink` elements carry the data.

use crate::fail;
use aaacord_types::media::MediaError;
use libloading::os::unix::{Library, RTLD_GLOBAL, RTLD_NOW};
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_ulong, c_void};
use std::marker::PhantomData;
use std::ptr::{self, NonNull};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

pub(crate) const MISSING: &str = "Install GStreamer to play and share video.";
const BROKEN: &str = "Video unavailable.";

type Object = *mut c_void;
/// A signal handler with its real signature erased, as GObject takes it.
type Handler = unsafe extern "C" fn();
type Notify = unsafe extern "C" fn(*mut c_void, *mut c_void);

/// `GstBuffer` up to its timestamps, which are plain fields without accessors.
#[repr(C)]
struct Buffer {
    kind: usize,
    refcount: c_int,
    lockstate: c_int,
    flags: c_uint,
    functions: [*mut c_void; 3],
    private_int: c_uint,
    private: *mut c_void,
    pool: *mut c_void,
    pts: u64,
    dts: u64,
    duration: u64,
}

#[repr(C)]
struct MapInfo {
    memory: *mut c_void,
    flags: c_int,
    data: *mut u8,
    size: usize,
    maxsize: usize,
    user_data: [*mut c_void; 4],
    reserved: [*mut c_void; 4],
}

/// `GstVideoMeta` up to its row layout.
#[repr(C)]
struct VideoMeta {
    meta_flags: c_int,
    meta_info: *const c_void,
    buffer: *mut Buffer,
    flags: c_int,
    format: c_int,
    id: c_int,
    width: c_uint,
    height: c_uint,
    planes: c_uint,
    offset: [usize; 4],
    stride: [c_int; 4],
}

/// `GstVideoCropMeta`.
#[repr(C)]
struct CropMeta {
    meta_flags: c_int,
    info: *const c_void,
    area: [c_uint; 4],
}

/// `GValue`.
#[repr(C)]
struct Value {
    kind: usize,
    data: [u64; 2],
}

/// `GstAppSrcCallbacks`.
#[repr(C)]
struct SourceCallbacks {
    need_data: Option<unsafe extern "C" fn(Object, c_uint, *mut c_void)>,
    enough_data: Option<unsafe extern "C" fn(Object, *mut c_void)>,
    seek_data: Option<unsafe extern "C" fn(Object, u64, *mut c_void) -> c_int>,
    reserved: [*mut c_void; 4],
}

/// `GstAppSinkCallbacks`; later versions name some of the reserved slots.
#[repr(C)]
struct SinkCallbacks {
    eos: Option<unsafe extern "C" fn(Object, *mut c_void)>,
    new_preroll: Option<unsafe extern "C" fn(Object, *mut c_void) -> c_int>,
    new_sample: Option<unsafe extern "C" fn(Object, *mut c_void) -> c_int>,
    reserved: [*mut c_void; 4],
}

macro_rules! api {
    ($($library:literal { $($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)* })*) => {
        #[allow(dead_code)]
        struct Api {
            $($($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*)*
            /// Never unloaded: GLib types cannot be.
            _libraries: Vec<Library>,
        }
        impl Api {
            fn load() -> Option<Self> {
                let mut libraries = Vec::new();
                $(
                    // SAFETY: a system library whose initialisers have no preconditions.
                    let library =
                        unsafe { Library::open(Some($library), RTLD_NOW | RTLD_GLOBAL) }.ok()?;
                    $(
                        // SAFETY: the signature is the one in GStreamer's stable 1.x headers.
                        let $name = unsafe {
                            *library
                                .get::<unsafe extern "C" fn($($arg),*) $(-> $ret)?>(
                                    concat!(stringify!($name), "\0").as_bytes(),
                                )
                                .ok()?
                        };
                    )*
                    libraries.push(library);
                )*
                Some(Self { $($($name,)*)* _libraries: libraries })
            }
        }
    };
}

api! {
    "libgobject-2.0.so.0" {
        g_error_free: fn(*mut c_void);
        g_value_array_new: fn(c_uint) -> *mut c_void;
        g_value_array_append: fn(*mut c_void, *const Value) -> *mut c_void;
        g_value_init: fn(*mut Value, usize) -> *mut Value;
        g_value_set_object: fn(*mut Value, Object);
        g_value_unset: fn(*mut Value);
        g_signal_connect_data:
            fn(Object, *const c_char, Handler, *mut c_void, Option<Notify>, c_int) -> c_ulong;
    }
    "libgstreamer-1.0.so.0" {
        gst_init_check: fn(*mut c_int, *mut *mut *mut c_char, *mut *mut c_void) -> c_int;
        gst_parse_launch: fn(*const c_char, *mut *mut c_void) -> Object;
        gst_object_unref: fn(Object);
        gst_mini_object_unref: fn(*mut c_void);
        gst_util_set_object_arg: fn(Object, *const c_char, *const c_char);
        gst_bin_get_by_name: fn(Object, *const c_char) -> Object;
        gst_element_factory_find: fn(*const c_char) -> Object;
        gst_element_set_state: fn(Object, c_int) -> c_int;
        gst_element_get_state: fn(Object, *mut c_int, *mut c_int, u64) -> c_int;
        gst_element_seek_simple: fn(Object, c_int, c_int, i64) -> c_int;
        gst_element_query_duration: fn(Object, c_int, *mut i64) -> c_int;
        gst_element_send_event: fn(Object, *mut c_void) -> c_int;
        gst_element_get_bus: fn(Object) -> Object;
        gst_bus_pop_filtered: fn(Object, c_int) -> *mut c_void;
        gst_buffer_new_allocate: fn(*mut c_void, usize, *mut c_void) -> *mut Buffer;
        gst_buffer_fill: fn(*mut Buffer, usize, *const c_void, usize) -> usize;
        gst_buffer_map: fn(*mut Buffer, *mut MapInfo, c_int) -> c_int;
        gst_buffer_unmap: fn(*mut Buffer, *mut MapInfo);
        gst_buffer_get_meta: fn(*mut Buffer, usize) -> *const CropMeta;
        gst_sample_get_buffer: fn(*mut c_void) -> *mut Buffer;
        gst_sample_get_caps: fn(*mut c_void) -> *mut c_void;
        gst_caps_get_structure: fn(*mut c_void, c_uint) -> *mut c_void;
        gst_structure_get_int: fn(*mut c_void, *const c_char, *mut c_int) -> c_int;
        gst_structure_get_string: fn(*mut c_void, *const c_char) -> *const c_char;
        gst_structure_get_fraction:
            fn(*mut c_void, *const c_char, *mut c_int, *mut c_int) -> c_int;
        gst_structure_get_name: fn(*mut c_void) -> *const c_char;
        gst_caps_get_size: fn(*mut c_void) -> c_uint;
        gst_element_factory_get_type: fn() -> usize;
        gst_element_factory_can_sink_any_caps: fn(Object, *mut c_void) -> c_int;
        gst_plugin_feature_get_rank: fn(Object) -> c_uint;
        gst_sample_get_segment: fn(*mut c_void) -> *mut c_void;
        gst_segment_to_stream_time: fn(*const c_void, c_int, u64) -> u64;
        gst_bus_timed_pop_filtered: fn(Object, u64, c_int) -> *mut c_void;
    }
    "libgstapp-1.0.so.0" {
        gst_app_src_push_buffer: fn(Object, *mut Buffer) -> c_int;
        gst_app_src_end_of_stream: fn(Object) -> c_int;
        gst_app_src_set_callbacks: fn(
            Object,
            *mut SourceCallbacks,
            *mut c_void,
            Option<unsafe extern "C" fn(*mut c_void)>
        );
        gst_app_sink_try_pull_sample: fn(Object, u64) -> *mut c_void;
        gst_app_sink_is_eos: fn(Object) -> c_int;
        gst_app_sink_set_callbacks:
            fn(Object, *mut SinkCallbacks, *mut c_void, Option<unsafe extern "C" fn(*mut c_void)>);
    }
    "libgstvideo-1.0.so.0" {
        gst_video_event_new_upstream_force_key_unit: fn(u64, c_int, c_uint) -> *mut c_void;
        gst_buffer_get_video_meta: fn(*mut Buffer) -> *const VideoMeta;
        gst_video_crop_meta_api_get_type: fn() -> usize;
    }
}

/// The lowest rank `decodebin` uses on its own.
const MARGINAL: c_uint = 64;
const FORMAT_TIME: c_int = 3;
const NO_TIME: u64 = u64::MAX;
const MESSAGE_ERROR: c_int = 2;

fn api() -> Result<&'static Api, MediaError> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| {
        let api = Api::load()?;
        // SAFETY: no arguments to parse and no error wanted. Runs once.
        let ready =
            unsafe { (api.gst_init_check)(ptr::null_mut(), ptr::null_mut(), ptr::null_mut()) };
        (ready != 0).then_some(api)
    })
    .as_ref()
    .ok_or_else(|| fail(MISSING))
}

fn text(value: &str) -> Result<CString, MediaError> {
    CString::new(value).map_err(|_| fail(BROKEN))
}

/// Loads GStreamer, or says that it is missing.
pub(crate) fn available() -> Result<(), MediaError> {
    api().map(|_| ())
}

/// Whether an element of this name is installed and ranked for `decodebin` to use.
pub(crate) fn autoplugs(name: &str) -> bool {
    factory(name, |api, found| {
        // SAFETY: a live factory, which is a plugin feature.
        unsafe { (api.gst_plugin_feature_get_rank)(found) >= MARGINAL }
    })
}

/// Whether an element of this name is installed. Loads GStreamer.
pub(crate) fn has_element(name: &str) -> bool {
    factory(name, |_, _| true)
}

/// `accept` of the factory of this name, false when there is none.
fn factory(name: &str, accept: impl FnOnce(&Api, Object) -> bool) -> bool {
    let (Ok(api), Ok(name)) = (api(), text(name)) else {
        return false;
    };
    // SAFETY: returns a reference that is released here.
    unsafe {
        let found = (api.gst_element_factory_find)(name.as_ptr());
        if found.is_null() {
            return false;
        }
        let accepted = accept(api, found);
        (api.gst_object_unref)(found);
        accepted
    }
}

/// `GstState`, for [`Pipeline::set_state`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Null = 1,
    Ready = 2,
    Paused = 3,
    Playing = 4,
}

/// Stopped and released when dropped. Elements taken from it must not outlive it, which
/// their lifetimes enforce by borrowing.
pub(crate) struct Pipeline {
    api: &'static Api,
    raw: Object,
    bus: Object,
}

// SAFETY: GStreamer objects are reference counted atomically and lock internally.
unsafe impl Send for Pipeline {}
// SAFETY: as above.
unsafe impl Sync for Pipeline {}

impl Pipeline {
    /// `description` is `gst-launch` syntax. Never put text from a message or a file name
    /// into it; set those with [`Element::set`].
    pub fn parse(description: &str) -> Result<Self, MediaError> {
        let api = api()?;
        let description = text(description)?;
        // SAFETY: a floating or full reference that Drop releases. An error may accompany a
        // partly built pipeline, which is refused.
        unsafe {
            let mut error = ptr::null_mut();
            let raw = (api.gst_parse_launch)(description.as_ptr(), &mut error);
            let failed = !error.is_null();
            if failed {
                (api.g_error_free)(error);
            }
            if raw.is_null() {
                return Err(fail(BROKEN));
            }
            let bus = (api.gst_element_get_bus)(raw);
            let pipeline = Self { api, raw, bus };
            if failed || bus.is_null() {
                return Err(fail(BROKEN));
            }
            Ok(pipeline)
        }
    }

    /// The element given `name=` in the description.
    pub fn element(&self, name: &str) -> Result<Element, MediaError> {
        let name = text(name)?;
        // SAFETY: returns a new reference, released by Element.
        let raw = unsafe { (self.api.gst_bin_get_by_name)(self.raw, name.as_ptr()) };
        let raw = NonNull::new(raw).ok_or_else(|| fail(BROKEN))?;
        Ok(Element { api: self.api, raw })
    }

    /// Asks for a state; false when the pipeline refuses at once.
    pub fn set_state(&self, state: State) -> bool {
        // SAFETY: a live pipeline.
        unsafe { (self.api.gst_element_set_state)(self.raw, state as c_int) != 0 }
    }

    /// Waits for the last requested state. False on failure or timeout; live pipelines
    /// report success without data.
    #[allow(dead_code)]
    pub fn settle(&self, limit: Duration) -> bool {
        let limit = u64::try_from(limit.as_nanos()).unwrap_or(NO_TIME - 1);
        // SAFETY: a live pipeline; the states are not wanted.
        let result = unsafe {
            (self.api.gst_element_get_state)(self.raw, ptr::null_mut(), ptr::null_mut(), limit)
        };
        matches!(result, 1 | 3)
    }

    /// Flushes and moves to `to`, exactly rather than to the nearest keyframe.
    pub fn seek(&self, to: Duration) -> bool {
        const ACCURATE: c_int = 2;
        self.flush_to(to, ACCURATE)
    }

    /// Flushes and moves to the keyframe at or before `to`.
    pub fn seek_keyframe(&self, to: Duration) -> bool {
        const KEY_UNIT: c_int = 4;
        const SNAP_BEFORE: c_int = 32;
        self.flush_to(to, KEY_UNIT | SNAP_BEFORE)
    }

    fn flush_to(&self, to: Duration, how: c_int) -> bool {
        const FLUSH: c_int = 1;
        let to = i64::try_from(to.as_nanos()).unwrap_or(i64::MAX);
        // SAFETY: a live pipeline.
        unsafe { (self.api.gst_element_seek_simple)(self.raw, FORMAT_TIME, FLUSH | how, to) != 0 }
    }

    /// Waits for every sink to reach the end. False on an error or after `limit`.
    #[allow(dead_code)]
    pub fn wait_end(&self, limit: Duration) -> bool {
        /// The size of `GstMiniObject`, which starts messages, before their type.
        const MINI_OBJECT: usize = 64;
        const MESSAGE_END: c_int = 1;
        let limit = u64::try_from(limit.as_nanos()).unwrap_or(NO_TIME - 1);
        // SAFETY: the message, if any, holds its type after the mini object and is released
        // here.
        unsafe {
            let message =
                (self.api.gst_bus_timed_pop_filtered)(self.bus, limit, MESSAGE_END | MESSAGE_ERROR);
            if message.is_null() {
                return false;
            }
            let kind = *message.cast::<u8>().add(MINI_OBJECT).cast::<c_int>();
            (self.api.gst_mini_object_unref)(message);
            kind == MESSAGE_END
        }
    }

    pub fn duration(&self) -> Option<Duration> {
        let mut nanos = 0;
        // SAFETY: `nanos` is valid for the call.
        let known =
            unsafe { (self.api.gst_element_query_duration)(self.raw, FORMAT_TIME, &mut nanos) };
        (known != 0 && nanos > 0).then(|| Duration::from_nanos(nanos as u64))
    }

    /// Whether any element has reported an error since the last call. Never blocks.
    pub fn failed(&self) -> bool {
        // SAFETY: the message, if any, is released here.
        unsafe {
            let message = (self.api.gst_bus_pop_filtered)(self.bus, MESSAGE_ERROR);
            if !message.is_null() {
                (self.api.gst_mini_object_unref)(message);
            }
            !message.is_null()
        }
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        // SAFETY: the references made in `parse`. Going to Null joins the streaming threads.
        unsafe {
            (self.api.gst_element_set_state)(self.raw, State::Null as c_int);
            if !self.bus.is_null() {
                (self.api.gst_object_unref)(self.bus);
            }
            (self.api.gst_object_unref)(self.raw);
        }
    }
}

/// A counted reference to an element. The calls for `appsrc` and `appsink` must only be
/// made on those.
pub(crate) struct Element {
    api: &'static Api,
    raw: NonNull<c_void>,
}

// SAFETY: as for Pipeline.
unsafe impl Send for Element {}
// SAFETY: as for Pipeline.
unsafe impl Sync for Element {}

impl Element {
    /// Sets a property from its text form. Unknown names are ignored with a GLib warning.
    pub fn set(&self, property: &str, value: &str) -> Result<(), MediaError> {
        let (property, value) = (text(property)?, text(value)?);
        // SAFETY: a live object and NUL-terminated text.
        unsafe {
            (self.api.gst_util_set_object_arg)(self.raw.as_ptr(), property.as_ptr(), value.as_ptr())
        };
        Ok(())
    }

    /// Asks the encoder upstream of this element for a keyframe with its headers.
    pub fn force_key(&self) -> bool {
        // SAFETY: the element takes the event.
        unsafe {
            let event = (self.api.gst_video_event_new_upstream_force_key_unit)(NO_TIME, 1, 0);
            (self.api.gst_element_send_event)(self.raw.as_ptr(), event) != 0
        }
    }

    /// `appsrc`: queues a copy of `data`. False once the pipeline is stopping or failed.
    pub fn push(&self, data: &[u8], at: Option<Duration>, length: Option<Duration>) -> bool {
        push(self.api, self.raw.as_ptr(), data, at, length)
    }

    /// `appsrc`: calls `wanted` on the streaming thread each time the queue has run dry,
    /// which is also when everything pushed before has been dealt with downstream.
    pub fn on_need(&self, wanted: impl Fn() + Send + Sync + 'static) {
        type Wanted = Box<dyn Fn() + Send + Sync>;
        unsafe extern "C" fn need(_: Object, _: c_uint, data: *mut c_void) {
            // SAFETY: `data` is the box below, alive until the source releases it.
            let wanted = unsafe { &*data.cast::<Wanted>() };
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(wanted));
        }
        let data: Box<Wanted> = Box::new(Box::new(wanted));
        self.source_callbacks(need, None, data);
    }

    /// `appsrc` with `stream-type=random-access`: serves `read(offset, length)` as the
    /// parser downstream asks. An empty answer is the end.
    pub fn serve(&self, read: impl FnMut(u64, usize) -> Vec<u8> + Send + 'static) {
        type Read = Box<dyn FnMut(u64, usize) -> Vec<u8> + Send>;
        struct Served {
            api: &'static Api,
            state: Mutex<(u64, Read)>,
        }
        unsafe extern "C" fn need(source: Object, length: c_uint, data: *mut c_void) {
            // SAFETY: `data` is the box below, alive until the source releases it.
            let served = unsafe { &*data.cast::<Served>() };
            let mut state = served.state.lock().unwrap_or_else(PoisonError::into_inner);
            let (at, read) = &mut *state;
            let chunk = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                read(*at, length as usize)
            }))
            .unwrap_or_default();
            if chunk.is_empty() || !push(served.api, source, &chunk, None, None) {
                // SAFETY: the source that is calling.
                unsafe { (served.api.gst_app_src_end_of_stream)(source) };
            } else {
                *at += chunk.len() as u64;
            }
        }
        unsafe extern "C" fn seek(_: Object, offset: u64, data: *mut c_void) -> c_int {
            // SAFETY: as above.
            let served = unsafe { &*data.cast::<Served>() };
            served
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .0 = offset;
            1
        }
        let data = Box::new(Served {
            api: self.api,
            state: Mutex::new((0, Box::new(read))),
        });
        self.source_callbacks(need, Some(seek), data);
    }

    fn source_callbacks<T>(
        &self,
        need: unsafe extern "C" fn(Object, c_uint, *mut c_void),
        seek: Option<unsafe extern "C" fn(Object, u64, *mut c_void) -> c_int>,
        data: Box<T>,
    ) {
        unsafe extern "C" fn release<T>(data: *mut c_void) {
            // SAFETY: made by Box::into_raw below, released once by the source.
            drop(unsafe { Box::from_raw(data.cast::<T>()) });
        }
        let mut callbacks = SourceCallbacks {
            need_data: Some(need),
            enough_data: None,
            seek_data: seek,
            reserved: [ptr::null_mut(); 4],
        };
        // SAFETY: the source copies the table and owns `data` until it calls `release`.
        unsafe {
            (self.api.gst_app_src_set_callbacks)(
                self.raw.as_ptr(),
                &mut callbacks,
                Box::into_raw(data).cast(),
                Some(release::<T>),
            );
        }
    }

    /// `decodebin`: lets it use only the factories in `names`, tried in that order, and none
    /// for a format that `accept` refuses. Given this way, the others play no part in
    /// negotiating either.
    pub fn autoplug_only(
        &self,
        names: &'static [&'static str],
        accept: impl Fn(&Format<'_>) -> bool + Send + Sync + 'static,
    ) {
        type Accept = Box<dyn Fn(&Format<'_>) -> bool + Send + Sync>;
        struct Chooser {
            api: &'static Api,
            names: &'static [&'static str],
            accept: Accept,
        }
        unsafe extern "C" fn factories(
            _: Object,
            _: Object,
            caps: *mut c_void,
            data: *mut c_void,
        ) -> *mut c_void {
            // SAFETY: `data` is the box below, alive as long as the handler is connected;
            // the caps are live for the call. The array and what it holds are GObject's.
            unsafe {
                let chooser = &*data.cast::<Chooser>();
                let api = chooser.api;
                let list = (api.g_value_array_new)(0);
                let accepted = Format::of(api, caps).is_some_and(|format| {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        (chooser.accept)(&format)
                    }))
                    .unwrap_or(false)
                });
                if !accepted {
                    return list;
                }
                for name in chooser.names {
                    let Ok(name) = CString::new(*name) else {
                        continue;
                    };
                    let factory = (api.gst_element_factory_find)(name.as_ptr());
                    if factory.is_null() {
                        continue;
                    }
                    if (api.gst_plugin_feature_get_rank)(factory) >= MARGINAL
                        && (api.gst_element_factory_can_sink_any_caps)(factory, caps) != 0
                    {
                        let mut value = Value {
                            kind: 0,
                            data: [0; 2],
                        };
                        (api.g_value_init)(&mut value, (api.gst_element_factory_get_type)());
                        (api.g_value_set_object)(&mut value, factory);
                        (api.g_value_array_append)(list, &value);
                        (api.g_value_unset)(&mut value);
                    }
                    (api.gst_object_unref)(factory);
                }
                list
            }
        }
        let data = Box::new(Chooser {
            api: self.api,
            names,
            accept: Box::new(accept),
        });
        // SAFETY: GObject calls it with the signature of `autoplug-factories`.
        let handler = unsafe {
            std::mem::transmute::<
                unsafe extern "C" fn(Object, Object, *mut c_void, *mut c_void) -> *mut c_void,
                Handler,
            >(factories)
        };
        self.connect(c"autoplug-factories", handler, data);
    }

    /// `decodebin`: reports the media type of a stream that nothing could decode.
    pub fn on_unknown_type(&self, report: impl Fn(&str) + Send + Sync + 'static) {
        type Report = Box<dyn Fn(&str) + Send + Sync>;
        struct Reporter {
            api: &'static Api,
            report: Report,
        }
        unsafe extern "C" fn unknown(_: Object, _: Object, caps: *mut c_void, data: *mut c_void) {
            // SAFETY: as for `autoplug-select`.
            unsafe {
                let reporter = &*data.cast::<Reporter>();
                if let Some(format) = Format::of(reporter.api, caps) {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        (reporter.report)(format.name())
                    }));
                }
            }
        }
        let data = Box::new(Reporter {
            api: self.api,
            report: Box::new(report),
        });
        // SAFETY: GObject calls it with the signature of `unknown-type`.
        let handler = unsafe {
            std::mem::transmute::<
                unsafe extern "C" fn(Object, Object, *mut c_void, *mut c_void),
                Handler,
            >(unknown)
        };
        self.connect(c"unknown-type", handler, data);
    }

    fn connect<T>(&self, signal: &CStr, handler: Handler, data: Box<T>) {
        unsafe extern "C" fn release<T>(data: *mut c_void, _closure: *mut c_void) {
            // SAFETY: made by Box::into_raw below, released once with the closure.
            drop(unsafe { Box::from_raw(data.cast::<T>()) });
        }
        // SAFETY: a live object, which owns `data` until it calls `release`.
        unsafe {
            (self.api.g_signal_connect_data)(
                self.raw.as_ptr(),
                signal.as_ptr(),
                handler,
                Box::into_raw(data).cast(),
                Some(release::<T>),
                0,
            );
        }
    }

    /// `appsrc`: no more data will come.
    #[allow(dead_code)]
    pub fn finish(&self) {
        // SAFETY: a live appsrc.
        unsafe { (self.api.gst_app_src_end_of_stream)(self.raw.as_ptr()) };
    }

    /// `appsink`: the next sample, waiting at most `limit`. `None` on timeout or at the end,
    /// which [`Self::ended`] tells apart.
    pub fn pull(&self, limit: Duration) -> Option<Sample> {
        let limit = u64::try_from(limit.as_nanos()).unwrap_or(NO_TIME - 1);
        // SAFETY: returns a reference that Sample releases.
        let raw = unsafe { (self.api.gst_app_sink_try_pull_sample)(self.raw.as_ptr(), limit) };
        NonNull::new(raw).map(|raw| Sample { api: self.api, raw })
    }

    /// `appsink`: the stream ended and every sample was taken.
    pub fn ended(&self) -> bool {
        // SAFETY: a live appsink.
        unsafe { (self.api.gst_app_sink_is_eos)(self.raw.as_ptr()) != 0 }
    }

    /// `appsink`: calls `wake` on a streaming thread for each new sample and at the end.
    /// It must be quick and must not touch the pipeline.
    #[allow(dead_code)]
    pub fn on_sample(&self, wake: impl Fn() + Send + Sync + 'static) {
        type Wake = Box<dyn Fn() + Send + Sync>;
        fn call(data: *mut c_void) {
            // SAFETY: `data` is the box below, alive until `release` runs.
            let wake = unsafe { &*data.cast::<Wake>() };
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(wake));
        }
        unsafe extern "C" fn eos(_: Object, data: *mut c_void) {
            call(data);
        }
        unsafe extern "C" fn sample(_: Object, data: *mut c_void) -> c_int {
            call(data);
            0
        }
        unsafe extern "C" fn release(data: *mut c_void) {
            // SAFETY: made by Box::into_raw below, released once by the sink.
            drop(unsafe { Box::from_raw(data.cast::<Wake>()) });
        }
        let data: Box<Wake> = Box::new(Box::new(wake));
        let mut callbacks = SinkCallbacks {
            eos: Some(eos),
            new_preroll: Some(sample),
            new_sample: Some(sample),
            reserved: [ptr::null_mut(); 4],
        };
        // SAFETY: the sink copies the table and owns `data` until it calls `release`.
        unsafe {
            (self.api.gst_app_sink_set_callbacks)(
                self.raw.as_ptr(),
                &mut callbacks,
                Box::into_raw(data).cast(),
                Some(release),
            );
        }
    }
}

fn push(
    api: &Api,
    source: Object,
    data: &[u8],
    at: Option<Duration>,
    length: Option<Duration>,
) -> bool {
    let nanos = |time: Option<Duration>| {
        time.map_or(NO_TIME, |t| u64::try_from(t.as_nanos()).unwrap_or(NO_TIME))
    };
    // SAFETY: a new buffer of `data`'s size, writable while it has one reference, given
    // to the source.
    unsafe {
        let buffer = (api.gst_buffer_new_allocate)(ptr::null_mut(), data.len(), ptr::null_mut());
        if buffer.is_null() {
            return false;
        }
        (api.gst_buffer_fill)(buffer, 0, data.as_ptr().cast(), data.len());
        (*buffer).pts = nanos(at);
        (*buffer).duration = nanos(length);
        (api.gst_app_src_push_buffer)(source, buffer) == 0
    }
}

impl Drop for Element {
    fn drop(&mut self) {
        // SAFETY: the reference this value owns.
        unsafe { (self.api.gst_object_unref)(self.raw.as_ptr()) };
    }
}

/// One buffer with the format it arrived in.
pub(crate) struct Sample {
    api: &'static Api,
    raw: NonNull<c_void>,
}

// SAFETY: samples are immutable and counted atomically.
unsafe impl Send for Sample {}

impl Sample {
    fn buffer(&self) -> *mut Buffer {
        // SAFETY: borrowed from the live sample.
        unsafe { (self.api.gst_sample_get_buffer)(self.raw.as_ptr()) }
    }

    fn time(&self, field: impl Fn(&Buffer) -> u64) -> Option<Duration> {
        // SAFETY: null or a live buffer whose public fields never move.
        let value = unsafe { self.buffer().as_ref() }.map(field)?;
        (value != NO_TIME).then(|| Duration::from_nanos(value))
    }

    pub fn at(&self) -> Option<Duration> {
        self.time(|buffer| buffer.pts)
    }

    pub fn length(&self) -> Option<Duration> {
        self.time(|buffer| buffer.duration)
    }

    /// Where the first plane starts and how far apart its rows are, when the buffer says.
    pub fn rows(&self) -> Option<(usize, usize)> {
        let buffer = self.buffer();
        if buffer.is_null() {
            return None;
        }
        // SAFETY: null or metadata owned by the live buffer.
        let meta = unsafe { (self.api.gst_buffer_get_video_meta)(buffer).as_ref() }?;
        Some((meta.offset[0], usize::try_from(meta.stride[0]).ok()?))
    }

    /// The part of the picture that is meant to be shown, as x, y, width and height.
    pub fn crop(&self) -> Option<[u32; 4]> {
        let buffer = self.buffer();
        if buffer.is_null() {
            return None;
        }
        // SAFETY: as above; the type is the one asked for.
        unsafe {
            let kind = (self.api.gst_video_crop_meta_api_get_type)();
            (self.api.gst_buffer_get_meta)(buffer, kind)
                .as_ref()
                .map(|meta| meta.area)
        }
    }

    /// Hands the bytes to `take`. `None` when they cannot be read.
    pub fn read<T>(&self, take: impl FnOnce(&[u8]) -> T) -> Option<T> {
        struct Mapped<'a> {
            api: &'a Api,
            buffer: *mut Buffer,
            info: MapInfo,
        }
        impl Drop for Mapped<'_> {
            fn drop(&mut self) {
                // SAFETY: pairs with the successful map.
                unsafe { (self.api.gst_buffer_unmap)(self.buffer, &mut self.info) };
            }
        }
        const READ: c_int = 1;
        let buffer = self.buffer();
        if buffer.is_null() {
            return None;
        }
        // SAFETY: MapInfo is plain data that the call fills in.
        let mut info: MapInfo = unsafe { std::mem::zeroed() };
        // SAFETY: a live buffer, unmapped by Mapped even if `take` panics.
        if unsafe { (self.api.gst_buffer_map)(buffer, &mut info, READ) } == 0 {
            return None;
        }
        let mapped = Mapped {
            api: self.api,
            buffer,
            info,
        };
        let bytes = if mapped.info.data.is_null() {
            &[]
        } else {
            // SAFETY: valid for reads until `mapped` drops.
            unsafe { std::slice::from_raw_parts(mapped.info.data, mapped.info.size) }
        };
        Some(take(bytes))
    }

    /// The position in the file, unlike [`Self::at`], which counts from wherever the parser
    /// started. `None` for a buffer outside what was asked for.
    pub fn stream_time(&self) -> Option<Duration> {
        let at = u64::try_from(self.at()?.as_nanos()).ok()?;
        // SAFETY: null or the segment borrowed from the live sample.
        let time = unsafe {
            let segment = (self.api.gst_sample_get_segment)(self.raw.as_ptr());
            if segment.is_null() {
                return None;
            }
            (self.api.gst_segment_to_stream_time)(segment, FORMAT_TIME, at)
        };
        (time != NO_TIME).then(|| Duration::from_nanos(time))
    }

    /// Where each of the first two planes starts and how far apart its rows are, when the
    /// buffer says; otherwise they are laid out as the format's default.
    pub fn planes(&self) -> Option<[(usize, usize); 2]> {
        let buffer = self.buffer();
        if buffer.is_null() {
            return None;
        }
        // SAFETY: null or metadata of the live buffer.
        let meta = unsafe { (self.api.gst_buffer_get_video_meta)(buffer).as_ref() }?;
        let plane = |i: usize| Some((meta.offset[i], usize::try_from(meta.stride[i]).ok()?));
        if meta.planes < 2 {
            return None;
        }
        Some([plane(0)?, plane(1)?])
    }

    /// How the rows of an NV12 buffer of this size lie: bytes between them, and rows from
    /// the luma plane to the chroma. `None` for a layout a picture cannot be read from.
    pub fn nv12_layout(&self, width: u32, height: u32) -> Option<(usize, usize)> {
        // GStreamer's own layout, unless the buffer says otherwise.
        let [(start, stride), (chroma, other)] = self.planes().unwrap_or_else(|| {
            let stride = (width as usize).next_multiple_of(4);
            let rows = (height as usize).next_multiple_of(2);
            [(0, stride), (stride * rows, stride)]
        });
        (start == 0 && stride > 0 && other == stride && chroma % stride == 0)
            .then(|| (stride, chroma / stride))
    }

    pub fn format(&self) -> Option<Format<'_>> {
        // SAFETY: borrowed from the live sample.
        unsafe { Format::of(self.api, (self.api.gst_sample_get_caps)(self.raw.as_ptr())) }
    }

    /// A whole-number field of the format, such as `width`.
    pub fn int(&self, field: &str) -> Option<i32> {
        self.format()?.int(field)
    }

    /// A text field of the format, such as `colorimetry`.
    #[allow(dead_code)]
    pub fn string(&self, field: &str) -> Option<String> {
        self.format()?.string(field)
    }
}

impl Drop for Sample {
    fn drop(&mut self) {
        // SAFETY: the reference this value owns.
        unsafe { (self.api.gst_mini_object_unref)(self.raw.as_ptr()) };
    }
}

/// The first description in a set of caps, borrowed from them.
pub(crate) struct Format<'a> {
    api: &'static Api,
    structure: NonNull<c_void>,
    caps: PhantomData<&'a c_void>,
}

impl Format<'_> {
    /// # Safety
    /// `caps` is null or stays alive as long as the result.
    unsafe fn of(api: &'static Api, caps: *mut c_void) -> Option<Self> {
        // SAFETY: live caps, as promised; empty and ANY ones have no structure.
        unsafe {
            if caps.is_null() || (api.gst_caps_get_size)(caps) == 0 {
                return None;
            }
            Some(Self {
                api,
                structure: NonNull::new((api.gst_caps_get_structure)(caps, 0))?,
                caps: PhantomData,
            })
        }
    }

    /// The media type, such as `video/x-h264`.
    pub fn name(&self) -> &str {
        // SAFETY: text owned by the caps, which outlive `self`.
        unsafe {
            let name = (self.api.gst_structure_get_name)(self.structure.as_ptr());
            if name.is_null() {
                return "";
            }
            CStr::from_ptr(name).to_str().unwrap_or("")
        }
    }

    pub fn int(&self, field: &str) -> Option<i32> {
        let field = CString::new(field).ok()?;
        let mut value = 0;
        // SAFETY: `value` is valid for the call.
        let found = unsafe {
            (self.api.gst_structure_get_int)(self.structure.as_ptr(), field.as_ptr(), &mut value)
        };
        (found != 0).then_some(value)
    }

    pub fn fraction(&self, field: &str) -> Option<(i32, i32)> {
        let field = CString::new(field).ok()?;
        let (mut over, mut under) = (0, 0);
        // SAFETY: both are valid for the call.
        let found = unsafe {
            (self.api.gst_structure_get_fraction)(
                self.structure.as_ptr(),
                field.as_ptr(),
                &mut over,
                &mut under,
            )
        };
        (found != 0).then_some((over, under))
    }

    pub fn string(&self, field: &str) -> Option<String> {
        let field = CString::new(field).ok()?;
        // SAFETY: null or text owned by the caps, copied here.
        unsafe {
            let value =
                (self.api.gst_structure_get_string)(self.structure.as_ptr(), field.as_ptr());
            (!value.is_null()).then(|| CStr::from_ptr(value).to_string_lossy().into_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    const LIMIT: Duration = Duration::from_secs(10);

    #[test]
    fn a_pipeline_carries_bytes_times_and_format() {
        let pipeline = Pipeline::parse(
            "appsrc name=in format=time caps=video/x-raw,format=BGRA,width=2,height=1,framerate=30/1 \
             ! appsink name=out sync=false",
        )
        .unwrap();
        let (source, sink) = (
            pipeline.element("in").unwrap(),
            pipeline.element("out").unwrap(),
        );
        let woken = Arc::new(AtomicU32::new(0));
        let count = woken.clone();
        sink.on_sample(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        assert!(pipeline.set_state(State::Playing));
        let (at, length) = (Duration::from_millis(40), Duration::from_millis(33));
        assert!(source.push(&[1, 2, 3, 4, 5, 6, 7, 8], Some(at), Some(length)));
        let sample = sink.pull(LIMIT).unwrap();
        assert_eq!((sample.at(), sample.length()), (Some(at), Some(length)));
        assert_eq!(
            (sample.int("width"), sample.int("height")),
            (Some(2), Some(1))
        );
        assert_eq!(sample.string("format").as_deref(), Some("BGRA"));
        assert_eq!(sample.int("missing"), None);
        assert_eq!(
            sample.read(<[u8]>::to_vec),
            Some(vec![1, 2, 3, 4, 5, 6, 7, 8])
        );
        source.finish();
        assert!(sink.pull(LIMIT).is_none() && sink.ended());
        assert!(woken.load(Ordering::SeqCst) >= 1);
        assert!(!pipeline.failed());
        drop((source, sink, pipeline));
        assert_eq!(Arc::strong_count(&woken), 1, "the callback is released");
    }

    #[test]
    fn a_bad_description_or_name_is_an_error() {
        assert!(Pipeline::parse("no-such-element-here ! appsink").is_err());
        let pipeline = Pipeline::parse("fakesrc ! fakesink").unwrap();
        assert!(pipeline.element("missing").is_err());
        assert!(!has_element("no-such-element-here") && has_element("appsink"));
    }
}
