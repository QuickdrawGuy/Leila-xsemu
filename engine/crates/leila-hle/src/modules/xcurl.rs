#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_int, c_long, c_uint, c_void};
use std::sync::OnceLock;

use crate::{HleModule, hle_export};

type Code = c_int;
const CURLE_OK: Code = 0;
const CURLE_COULDNT_RESOLVE_HOST: Code = 6;
const CURLE_BAD_FUNCTION_ARGUMENT: Code = 43;
const CURL_ERROR_SIZE: usize = 256;

const CURLOPT_URL: c_int = 10_002;
const CURLOPT_ERRORBUFFER: c_int = 10_010;
const CURLOPT_PRIVATE: c_int = 10_103;
const CURLINFO_TYPEMASK: c_int = 0xf0_0000;
const CURLINFO_STRING: c_int = 0x10_0000;
const CURLINFO_LONG: c_int = 0x20_0000;
const CURLINFO_DOUBLE: c_int = 0x30_0000;
const CURLINFO_PTR: c_int = 0x40_0000;
const CURLINFO_SOCKET: c_int = 0x50_0000;
const CURLINFO_OFF_T: c_int = 0x60_0000;
const CURLINFO_EFFECTIVE_URL: c_int = CURLINFO_STRING + 1;
const CURLINFO_PRIVATE: c_int = CURLINFO_STRING + 21;

const OFFLINE: &CStr = c"Could not resolve host: the console is offline";

fn text(s: *const c_char) -> Option<&'static CStr> {
    (!s.is_null()).then(|| unsafe { CStr::from_ptr(s) })
}

fn give(bytes: &[u8]) -> *mut c_char {
    let mut b = Vec::with_capacity(8 + bytes.len() + 1);
    b.extend_from_slice(&(bytes.len() + 1).to_le_bytes());
    b.extend_from_slice(bytes);
    b.push(0);
    let b = Box::leak(b.into_boxed_slice());
    unsafe { b.as_mut_ptr().add(8).cast() }
}

pub extern "C" fn curl_free(p: *mut c_void) {
    if p.is_null() {
        return;
    }
    unsafe {
        let base = p.cast::<u8>().sub(8);
        let len = usize::from_le_bytes(base.cast::<[u8; 8]>().read());
        drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(base, 8 + len)));
    }
}

pub extern "C" fn curl_global_init(_flags: c_long) -> Code {
    tracing::info!("XCurl: initialized (offline: every transfer fails to resolve its host)");
    CURLE_OK
}
pub extern "C" fn curl_global_init_mem(_flags: c_long, _m: Ptr, _f: Ptr, _r: Ptr, _s: Ptr, _c: Ptr) -> Code {
    curl_global_init(0)
}
pub extern "C" fn xcurl_global_init_mem(_flags: c_long, _m: Ptr, _f: Ptr, _r: Ptr, _s: Ptr, _c: Ptr) -> Code {
    curl_global_init(0)
}
pub extern "C" fn curl_global_cleanup() {}
pub extern "C" fn xcurl_global_suspend() {}
pub extern "C" fn xcurl_global_resume() {}
pub extern "C" fn xcurl_global_set_request_limit(_limit: c_uint) {}
pub extern "C" fn curl_global_sslset(_id: c_int, _name: *const c_char, avail: *mut *const c_void) -> c_int {
    if !avail.is_null() {
        unsafe { avail.write(EMPTY.as_ptr().cast()) };
    }
    0
}
static EMPTY: [usize; 1] = [0];

type Ptr = *const c_void;

#[derive(Clone, Default)]
pub struct Easy {
    private: usize,
    error_buffer: usize,
    url: Option<Box<CStr>>,
}

fn easy<'a>(h: *mut Easy) -> Option<&'a mut Easy> {
    unsafe { h.as_mut() }
}

pub extern "C" fn curl_easy_init() -> *mut Easy {
    Box::into_raw(Box::default())
}
pub extern "C" fn curl_easy_cleanup(h: *mut Easy) {
    if !h.is_null() {
        drop(unsafe { Box::from_raw(h) });
    }
}
pub extern "C" fn curl_easy_duphandle(h: *mut Easy) -> *mut Easy {
    easy(h).map_or(std::ptr::null_mut(), |e| Box::into_raw(Box::new(e.clone())))
}
pub extern "C" fn curl_easy_reset(h: *mut Easy) {
    if let Some(e) = easy(h) {
        *e = Easy::default();
    }
}

pub extern "C" fn curl_easy_setopt(h: *mut Easy, option: c_int, value: usize) -> Code {
    let Some(e) = easy(h) else {
        return CURLE_BAD_FUNCTION_ARGUMENT;
    };
    match option {
        CURLOPT_PRIVATE => e.private = value,
        CURLOPT_ERRORBUFFER => e.error_buffer = value,
        CURLOPT_URL => e.url = text(value as *const c_char).map(Box::from),
        _ => {}
    }
    CURLE_OK
}

pub extern "C" fn curl_easy_perform(h: *mut Easy) -> Code {
    let Some(e) = easy(h) else {
        return CURLE_BAD_FUNCTION_ARGUMENT;
    };
    fail(e)
}

fn fail(e: &Easy) -> Code {
    tracing::debug!(url = ?e.url, "XCurl: transfer refused (offline)");
    if e.error_buffer != 0 {
        let message = OFFLINE.to_bytes_with_nul();
        unsafe {
            std::ptr::copy_nonoverlapping(message.as_ptr(), e.error_buffer as *mut u8, message.len().min(CURL_ERROR_SIZE));
        }
    }
    CURLE_COULDNT_RESOLVE_HOST
}

pub extern "C" fn curl_easy_getinfo(h: *mut Easy, info: c_int, out: *mut c_void) -> Code {
    let Some(e) = easy(h) else {
        return CURLE_BAD_FUNCTION_ARGUMENT;
    };
    if out.is_null() {
        return CURLE_BAD_FUNCTION_ARGUMENT;
    }
    unsafe {
        match (info, info & CURLINFO_TYPEMASK) {
            (CURLINFO_PRIVATE, _) => out.cast::<usize>().write(e.private),
            (CURLINFO_EFFECTIVE_URL, _) => {
                out.cast::<*const c_char>().write(e.url.as_deref().map_or(c"".as_ptr(), CStr::as_ptr));
            }
            (_, CURLINFO_STRING) => out.cast::<*const c_char>().write(c"".as_ptr()),
            (_, CURLINFO_LONG) => out.cast::<c_long>().write(0),
            (_, CURLINFO_DOUBLE) => out.cast::<f64>().write(0.0),
            (_, CURLINFO_PTR) => out.cast::<usize>().write(0),
            (_, CURLINFO_SOCKET) => out.cast::<usize>().write(usize::MAX),
            (_, CURLINFO_OFF_T) => out.cast::<i64>().write(0),
            _ => return CURLE_BAD_FUNCTION_ARGUMENT,
        }
    }
    CURLE_OK
}

pub extern "C" fn curl_easy_strerror(code: Code) -> *const c_char {
    match code {
        CURLE_OK => c"No error",
        CURLE_COULDNT_RESOLVE_HOST => c"Couldn't resolve host name",
        CURLE_BAD_FUNCTION_ARGUMENT => c"A libcurl function was given a bad argument",
        _ => c"Error (XCurl offline)",
    }
    .as_ptr()
}

fn escape(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b);
        } else {
            out.extend_from_slice(format!("%{b:02X}").as_bytes());
        }
    }
    out
}

fn unescape(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).filter(|h| h.iter().all(u8::is_ascii_hexdigit));
        match (bytes[i], hex) {
            (b'%', Some(h)) => {
                out.push(u8::from_str_radix(std::str::from_utf8(h).unwrap_or("0"), 16).unwrap_or(0));
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
}

fn input<'a>(s: *const c_char, len: c_int) -> Option<&'a [u8]> {
    if s.is_null() {
        return None;
    }
    Some(match usize::try_from(len).unwrap_or(0) {
        0 => text(s)?.to_bytes(),
        n => unsafe { std::slice::from_raw_parts(s.cast(), n) },
    })
}

pub extern "C" fn curl_easy_escape(_h: *mut Easy, s: *const c_char, len: c_int) -> *mut c_char {
    input(s, len).map_or(std::ptr::null_mut(), |b| give(&escape(b)))
}
pub extern "C" fn curl_escape(s: *const c_char, len: c_int) -> *mut c_char {
    curl_easy_escape(std::ptr::null_mut(), s, len)
}
pub extern "C" fn curl_easy_unescape(_h: *mut Easy, s: *const c_char, len: c_int, out_len: *mut c_int) -> *mut c_char {
    let Some(b) = input(s, len) else {
        return std::ptr::null_mut();
    };
    let plain = unescape(b);
    if !out_len.is_null() {
        unsafe { out_len.write(plain.len() as c_int) };
    }
    give(&plain)
}
pub extern "C" fn curl_unescape(s: *const c_char, len: c_int) -> *mut c_char {
    curl_easy_unescape(std::ptr::null_mut(), s, len, std::ptr::null_mut())
}

pub extern "C" fn curl_getdate(_s: *const c_char, _unused: *const i64) -> i64 {
    -1
}

#[repr(C)]
pub struct Slist {
    data: *mut c_char,
    next: *mut Slist,
}

pub extern "C" fn curl_slist_append(list: *mut Slist, s: *const c_char) -> *mut Slist {
    let Some(s) = text(s) else {
        return std::ptr::null_mut();
    };
    let node = Box::into_raw(Box::new(Slist { data: give(s.to_bytes()), next: std::ptr::null_mut() }));
    if list.is_null() {
        return node;
    }
    let mut at = list;
    unsafe {
        while !(*at).next.is_null() {
            at = (*at).next;
        }
        (*at).next = node;
    }
    list
}

pub extern "C" fn curl_slist_free_all(list: *mut Slist) {
    let mut at = list;
    while !at.is_null() {
        let node = unsafe { Box::from_raw(at) };
        curl_free(node.data.cast());
        at = node.next;
    }
}

pub struct Mime {
    #[allow(clippy::vec_box)]
    parts: Vec<Box<u8>>,
}

pub extern "C" fn curl_mime_init(_h: *mut Easy) -> *mut Mime {
    Box::into_raw(Box::new(Mime { parts: Vec::new() }))
}
pub extern "C" fn curl_mime_free(m: *mut Mime) {
    if !m.is_null() {
        drop(unsafe { Box::from_raw(m) });
    }
}
pub extern "C" fn curl_mime_addpart(m: *mut Mime) -> *mut c_void {
    let Some(m) = (unsafe { m.as_mut() }) else {
        return std::ptr::null_mut();
    };
    m.parts.push(Box::new(0));
    let part: &mut u8 = m.parts.last_mut().expect("just pushed");
    (part as *mut u8).cast()
}
pub extern "C" fn curl_mime_name(_p: Ptr, _s: *const c_char) -> Code {
    CURLE_OK
}
pub extern "C" fn curl_mime_filename(_p: Ptr, _s: *const c_char) -> Code {
    CURLE_OK
}
pub extern "C" fn curl_mime_type(_p: Ptr, _s: *const c_char) -> Code {
    CURLE_OK
}
pub extern "C" fn curl_mime_encoder(_p: Ptr, _s: *const c_char) -> Code {
    CURLE_OK
}
pub extern "C" fn curl_mime_filedata(_p: Ptr, _s: *const c_char) -> Code {
    CURLE_OK
}
pub extern "C" fn curl_mime_data(_p: Ptr, _data: *const c_char, _size: usize) -> Code {
    CURLE_OK
}
pub extern "C" fn curl_mime_data_cb(_p: Ptr, _size: i64, _read: Ptr, _seek: Ptr, _free: Ptr, _arg: Ptr) -> Code {
    CURLE_OK
}
pub extern "C" fn curl_mime_subparts(_p: Ptr, _m: *mut Mime) -> Code {
    CURLE_OK
}
pub extern "C" fn curl_mime_headers(_p: Ptr, _headers: *mut Slist, _take: c_int) -> Code {
    CURLE_OK
}
pub extern "C" fn curl_formadd(_post: *mut Ptr, _last: *mut Ptr, _option: c_int) -> c_int {
    7
}
pub extern "C" fn curl_formget(_form: Ptr, _arg: Ptr, _append: Ptr) -> c_int {
    0
}
pub extern "C" fn curl_formfree(_form: Ptr) {}

type MultiCode = c_int;
const CURLM_OK: MultiCode = 0;
const CURLM_BAD_HANDLE: MultiCode = 1;
const CURLM_BAD_EASY_HANDLE: MultiCode = 2;
const CURLM_ADDED_ALREADY: MultiCode = 7;
const CURLMSG_DONE: c_int = 1;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Message {
    msg: c_int,
    easy: *mut Easy,
    result: usize,
}

pub struct Multi {
    handles: Vec<(*mut Easy, bool)>,
    messages: VecDeque<Message>,
    current: Message,
}

fn multi<'a>(m: *mut Multi) -> Option<&'a mut Multi> {
    unsafe { m.as_mut() }
}

pub extern "C" fn curl_multi_init() -> *mut Multi {
    Box::into_raw(Box::new(Multi {
        handles: Vec::new(),
        messages: VecDeque::new(),
        current: Message { msg: 0, easy: std::ptr::null_mut(), result: 0 },
    }))
}
pub extern "C" fn curl_multi_cleanup(m: *mut Multi) -> MultiCode {
    if m.is_null() {
        return CURLM_BAD_HANDLE;
    }
    drop(unsafe { Box::from_raw(m) });
    CURLM_OK
}
pub extern "C" fn curl_multi_add_handle(m: *mut Multi, e: *mut Easy) -> MultiCode {
    let Some(m) = multi(m) else {
        return CURLM_BAD_HANDLE;
    };
    if e.is_null() {
        return CURLM_BAD_EASY_HANDLE;
    }
    if m.handles.iter().any(|(h, _)| *h == e) {
        return CURLM_ADDED_ALREADY;
    }
    m.handles.push((e, false));
    CURLM_OK
}
pub extern "C" fn curl_multi_remove_handle(m: *mut Multi, e: *mut Easy) -> MultiCode {
    let Some(m) = multi(m) else {
        return CURLM_BAD_HANDLE;
    };
    m.handles.retain(|(h, _)| *h != e);
    m.messages.retain(|msg| msg.easy != e);
    CURLM_OK
}
pub extern "C" fn curl_multi_perform(m: *mut Multi, running: *mut c_int) -> MultiCode {
    let Some(m) = multi(m) else {
        return CURLM_BAD_HANDLE;
    };
    for (e, done) in &mut m.handles {
        if !*done {
            *done = true;
            let result = easy(*e).map_or(CURLE_COULDNT_RESOLVE_HOST, |e| fail(e));
            m.messages.push_back(Message { msg: CURLMSG_DONE, easy: *e, result: result as usize });
        }
    }
    if !running.is_null() {
        unsafe { running.write(0) };
    }
    CURLM_OK
}
pub extern "C" fn curl_multi_info_read(m: *mut Multi, left: *mut c_int) -> *mut Message {
    let Some(m) = multi(m) else {
        return std::ptr::null_mut();
    };
    let next = m.messages.pop_front();
    if !left.is_null() {
        unsafe { left.write(m.messages.len() as c_int) };
    }
    match next {
        Some(msg) => {
            m.current = msg;
            &raw mut m.current
        }
        None => std::ptr::null_mut(),
    }
}
pub extern "C" fn curl_multi_wait(m: *mut Multi, _fds: Ptr, _n: c_uint, _timeout_ms: c_int, ready: *mut c_int) -> MultiCode {
    if m.is_null() {
        return CURLM_BAD_HANDLE;
    }
    if !ready.is_null() {
        unsafe { ready.write(0) };
    }
    CURLM_OK
}
pub extern "C" fn curl_multi_poll(m: *mut Multi, fds: Ptr, n: c_uint, timeout_ms: c_int, ready: *mut c_int) -> MultiCode {
    curl_multi_wait(m, fds, n, timeout_ms, ready)
}
pub extern "C" fn curl_multi_wakeup(m: *mut Multi) -> MultiCode {
    if m.is_null() { CURLM_BAD_HANDLE } else { CURLM_OK }
}
pub extern "C" fn curl_multi_setopt(m: *mut Multi, _option: c_int, _value: usize) -> MultiCode {
    if m.is_null() { CURLM_BAD_HANDLE } else { CURLM_OK }
}
pub extern "C" fn curl_multi_strerror(code: MultiCode) -> *const c_char {
    match code {
        CURLM_OK => c"No error",
        CURLM_BAD_HANDLE => c"Invalid multi handle",
        CURLM_BAD_EASY_HANDLE => c"Invalid easy handle",
        CURLM_ADDED_ALREADY => c"The easy handle is already added to a multi handle",
        _ => c"Error (XCurl offline)",
    }
    .as_ptr()
}

pub extern "C" fn curl_share_init() -> *mut u8 {
    Box::into_raw(Box::new(0u8))
}
pub extern "C" fn curl_share_setopt(s: *mut u8, _option: c_int, _value: usize) -> c_int {
    if s.is_null() { 3 } else { 0 }
}
pub extern "C" fn curl_share_cleanup(s: *mut u8) -> c_int {
    if s.is_null() {
        return 3;
    }
    drop(unsafe { Box::from_raw(s) });
    0
}
pub extern "C" fn curl_share_strerror(code: c_int) -> *const c_char {
    if code == 0 { c"No error" } else { c"Invalid share handle" }.as_ptr()
}

type UrlCode = c_int;
const CURLUE_OK: UrlCode = 0;
const CURLUE_BAD_HANDLE: UrlCode = 1;
const CURLUE_BAD_PARTPOINTER: UrlCode = 2;
const CURLUE_MALFORMED_INPUT: UrlCode = 3;
const CURLUE_UNKNOWN_PART: UrlCode = 9;
fn no_part(index: usize) -> UrlCode {
    match index {
        1..=6 => 9 + index as UrlCode,
        8 => 16,
        9 => 17,
        _ => 13,
    }
}

const URL: c_int = 0;
const PARTS: usize = 11;

#[derive(Clone, Default)]
pub struct Url {
    parts: [Option<String>; PARTS],
}

impl Url {
    fn parse(&mut self, url: &str) -> bool {
        let Some((scheme, rest)) = url.split_once("://") else {
            return false;
        };
        let (rest, fragment) = rest.split_once('#').map_or((rest, None), |(a, b)| (a, Some(b)));
        let (rest, query) = rest.split_once('?').map_or((rest, None), |(a, b)| (a, Some(b)));
        let (authority, path) = rest.find('/').map_or((rest, "/"), |i| (&rest[..i], &rest[i..]));
        let (user_info, host_port) = authority.rsplit_once('@').map_or((None, authority), |(a, b)| (Some(a), b));
        let (user, password) = match user_info {
            Some(u) => u.split_once(':').map_or((Some(u), None), |(a, b)| (Some(a), Some(b))),
            None => (None, None),
        };
        let (host, port) = match host_port.rsplit_once(':') {
            Some((h, p)) if !p.contains(']') && p.bytes().all(|b| b.is_ascii_digit()) => (h, Some(p)),
            _ => (host_port, None),
        };
        if host.is_empty() {
            return false;
        }
        let owned = |s: Option<&str>| s.map(str::to_owned);
        self.parts = Default::default();
        self.parts[1] = Some(scheme.to_owned());
        self.parts[2] = owned(user);
        self.parts[3] = owned(password);
        self.parts[5] = Some(host.to_owned());
        self.parts[6] = owned(port);
        self.parts[7] = Some(path.to_owned());
        self.parts[8] = owned(query);
        self.parts[9] = owned(fragment);
        true
    }

    fn whole(&self) -> Option<String> {
        let p = &self.parts;
        let mut out = format!("{}://", p[1].as_deref()?);
        if let Some(user) = &p[2] {
            out.push_str(user);
            if let Some(password) = &p[3] {
                out.push(':');
                out.push_str(password);
            }
            out.push('@');
        }
        out.push_str(p[5].as_deref()?);
        if let Some(port) = &p[6] {
            out.push(':');
            out.push_str(port);
        }
        out.push_str(p[7].as_deref().unwrap_or("/"));
        if let Some(query) = &p[8] {
            out.push('?');
            out.push_str(query);
        }
        if let Some(fragment) = &p[9] {
            out.push('#');
            out.push_str(fragment);
        }
        Some(out)
    }
}

fn url<'a>(u: *mut Url) -> Option<&'a mut Url> {
    unsafe { u.as_mut() }
}

pub extern "C" fn curl_url() -> *mut Url {
    Box::into_raw(Box::default())
}
pub extern "C" fn curl_url_cleanup(u: *mut Url) {
    if !u.is_null() {
        drop(unsafe { Box::from_raw(u) });
    }
}
pub extern "C" fn curl_url_dup(u: *mut Url) -> *mut Url {
    url(u).map_or(std::ptr::null_mut(), |u| Box::into_raw(Box::new(u.clone())))
}
pub extern "C" fn curl_url_set(u: *mut Url, what: c_int, content: *const c_char, _flags: c_uint) -> UrlCode {
    let Some(u) = url(u) else {
        return CURLUE_BAD_HANDLE;
    };
    let Some(index) = usize::try_from(what).ok().filter(|&i| i < PARTS) else {
        return CURLUE_UNKNOWN_PART;
    };
    let value = text(content).map(|c| c.to_string_lossy().into_owned());
    if what == URL {
        return match value {
            Some(v) if u.parse(&v) => CURLUE_OK,
            Some(_) => CURLUE_MALFORMED_INPUT,
            None => {
                *u = Url::default();
                CURLUE_OK
            }
        };
    }
    u.parts[index] = value;
    CURLUE_OK
}
pub extern "C" fn curl_url_get(u: *mut Url, what: c_int, out: *mut *mut c_char, _flags: c_uint) -> UrlCode {
    let Some(u) = url(u) else {
        return CURLUE_BAD_HANDLE;
    };
    if out.is_null() {
        return CURLUE_BAD_PARTPOINTER;
    }
    let Some(index) = usize::try_from(what).ok().filter(|&i| i < PARTS) else {
        return CURLUE_UNKNOWN_PART;
    };
    let value = match what {
        URL => u.whole(),
        7 => Some(u.parts[7].clone().unwrap_or_else(|| "/".into())),
        _ => u.parts[index].clone(),
    };
    unsafe { out.write(std::ptr::null_mut()) };
    match value {
        Some(v) => {
            unsafe { out.write(give(v.as_bytes())) };
            CURLUE_OK
        }
        None if what == URL => CURLUE_MALFORMED_INPUT,
        None => no_part(index),
    }
}

pub extern "C" fn curl_version() -> *const c_char {
    c"libcurl/7.76.0 (Leila, offline)".as_ptr()
}

#[repr(C)]
pub struct VersionInfo {
    age: c_int,
    version: *const c_char,
    version_num: c_uint,
    host: *const c_char,
    features: c_int,
    ssl_version: *const c_char,
    ssl_version_num: c_long,
    libz_version: *const c_char,
    protocols: *const *const c_char,
    ares: *const c_char,
    ares_num: c_int,
    libidn: *const c_char,
    iconv_ver_num: c_int,
    libssh_version: *const c_char,
    brotli_ver_num: c_uint,
    brotli_version: *const c_char,
    nghttp2_ver_num: c_uint,
    nghttp2_version: *const c_char,
    quic_version: *const c_char,
}

struct Shared<T>(T);
unsafe impl<T> Sync for Shared<T> {}
unsafe impl<T> Send for Shared<T> {}

pub extern "C" fn curl_version_info(_age: c_int) -> *const VersionInfo {
    static PROTOCOLS: Shared<[*const c_char; 3]> = Shared([c"http".as_ptr(), c"https".as_ptr(), std::ptr::null()]);
    static INFO: OnceLock<Shared<VersionInfo>> = OnceLock::new();
    let null = std::ptr::null();
    let info = INFO.get_or_init(|| {
        Shared(VersionInfo {
            age: 5,
            version: c"7.76.0".as_ptr(),
            version_num: 0x07_4c_00,
            host: c"x86_64-pc-win32".as_ptr(),
            features: 1 << 0 | 1 << 9,
            ssl_version: null,
            ssl_version_num: 0,
            libz_version: null,
            protocols: PROTOCOLS.0.as_ptr(),
            ares: null,
            ares_num: 0,
            libidn: null,
            iconv_ver_num: 0,
            libssh_version: null,
            brotli_ver_num: 0,
            brotli_version: null,
            nghttp2_ver_num: 0,
            nghttp2_version: null,
            quic_version: null,
        })
    });
    &info.0
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "xcurl",
        dlls: &["xcurl.dll"],
        exports: vec![
            hle_export!(curl_easy_cleanup),
            hle_export!(curl_easy_duphandle),
            hle_export!(curl_easy_escape),
            hle_export!(curl_easy_getinfo),
            hle_export!(curl_easy_init),
            hle_export!(curl_easy_perform),
            hle_export!(curl_easy_reset),
            hle_export!(curl_easy_setopt),
            hle_export!(curl_easy_strerror),
            hle_export!(curl_easy_unescape),
            hle_export!(curl_escape),
            hle_export!(curl_formadd),
            hle_export!(curl_formfree),
            hle_export!(curl_formget),
            hle_export!(curl_free),
            hle_export!(curl_getdate),
            hle_export!(curl_global_cleanup),
            hle_export!(curl_global_init),
            hle_export!(curl_global_init_mem),
            hle_export!(curl_global_sslset),
            hle_export!(curl_mime_addpart),
            hle_export!(curl_mime_data),
            hle_export!(curl_mime_data_cb),
            hle_export!(curl_mime_encoder),
            hle_export!(curl_mime_filedata),
            hle_export!(curl_mime_filename),
            hle_export!(curl_mime_free),
            hle_export!(curl_mime_headers),
            hle_export!(curl_mime_init),
            hle_export!(curl_mime_name),
            hle_export!(curl_mime_subparts),
            hle_export!(curl_mime_type),
            hle_export!(curl_multi_add_handle),
            hle_export!(curl_multi_cleanup),
            hle_export!(curl_multi_info_read),
            hle_export!(curl_multi_init),
            hle_export!(curl_multi_perform),
            hle_export!(curl_multi_poll),
            hle_export!(curl_multi_remove_handle),
            hle_export!(curl_multi_setopt),
            hle_export!(curl_multi_strerror),
            hle_export!(curl_multi_wait),
            hle_export!(curl_multi_wakeup),
            hle_export!(curl_share_cleanup),
            hle_export!(curl_share_init),
            hle_export!(curl_share_setopt),
            hle_export!(curl_share_strerror),
            hle_export!(curl_slist_append),
            hle_export!(curl_slist_free_all),
            hle_export!(curl_unescape),
            hle_export!(curl_url),
            hle_export!(curl_url_cleanup),
            hle_export!(curl_url_dup),
            hle_export!(curl_url_get),
            hle_export!(curl_url_set),
            hle_export!(curl_version),
            hle_export!(curl_version_info),
            hle_export!(xcurl_global_init_mem),
            hle_export!(xcurl_global_resume),
            hle_export!(xcurl_global_set_request_limit),
            hle_export!(xcurl_global_suspend),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn taken(p: *mut c_char) -> String {
        let s = text(p).unwrap().to_string_lossy().into_owned();
        curl_free(p.cast());
        s
    }

    #[test]
    fn every_export_of_the_library_is_served() {
        assert_eq!(module().exports.len(), 61);
    }

    #[test]
    fn transfers_fail_to_resolve_and_say_so() {
        assert_eq!(curl_global_init(3), CURLE_OK);
        let e = curl_easy_init();
        let mut errors = [0u8; CURL_ERROR_SIZE];
        assert_eq!(curl_easy_setopt(e, CURLOPT_ERRORBUFFER, errors.as_mut_ptr() as usize), CURLE_OK);
        assert_eq!(curl_easy_setopt(e, CURLOPT_PRIVATE, 0x77), CURLE_OK);
        assert_eq!(curl_easy_setopt(e, CURLOPT_URL, c"https://example.com/x".as_ptr() as usize), CURLE_OK);
        assert_eq!(curl_easy_setopt(e, 13, 30), CURLE_OK, "a timeout");
        assert_eq!(curl_easy_perform(e), CURLE_COULDNT_RESOLVE_HOST);
        assert!(CStr::from_bytes_until_nul(&errors).unwrap().to_bytes().starts_with(b"Could not resolve host"));
        let (mut private, mut code, mut effective) = (0usize, 9 as c_long, std::ptr::null::<c_char>());
        assert_eq!(curl_easy_getinfo(e, CURLINFO_PRIVATE, (&raw mut private).cast()), CURLE_OK);
        assert_eq!(curl_easy_getinfo(e, CURLINFO_LONG + 2, (&raw mut code).cast()), CURLE_OK);
        assert_eq!(curl_easy_getinfo(e, CURLINFO_EFFECTIVE_URL, (&raw mut effective).cast()), CURLE_OK);
        assert_eq!((private, code), (0x77, 0));
        assert_eq!(text(effective).unwrap().to_bytes(), b"https://example.com/x");
        let copy = curl_easy_duphandle(e);
        assert_eq!(curl_easy_getinfo(copy, CURLINFO_PRIVATE, (&raw mut private).cast()), CURLE_OK);
        assert_eq!(private, 0x77);
        curl_easy_cleanup(copy);
        curl_easy_cleanup(e);
        assert!(!curl_easy_strerror(CURLE_COULDNT_RESOLVE_HOST).is_null());
    }

    #[test]
    fn multi_handles_report_each_transfer_done() {
        let m = curl_multi_init();
        let (a, b) = (curl_easy_init(), curl_easy_init());
        assert_eq!(curl_multi_add_handle(m, a), CURLM_OK);
        assert_eq!(curl_multi_add_handle(m, b), CURLM_OK);
        assert_eq!(curl_multi_add_handle(m, a), CURLM_ADDED_ALREADY);
        let mut running = 9;
        assert_eq!(curl_multi_perform(m, &mut running), CURLM_OK);
        assert_eq!(running, 0);
        let mut left = 9;
        let mut seen = Vec::new();
        loop {
            let msg = curl_multi_info_read(m, &mut left);
            if msg.is_null() {
                break;
            }
            let msg = unsafe { *msg };
            assert_eq!((msg.msg, msg.result as c_int), (CURLMSG_DONE, CURLE_COULDNT_RESOLVE_HOST));
            seen.push(msg.easy);
        }
        assert_eq!((seen, left), (vec![a, b], 0));
        let mut ready = 9;
        assert_eq!(curl_multi_poll(m, std::ptr::null(), 0, 1000, &mut ready), CURLM_OK);
        assert_eq!(ready, 0);
        assert_eq!(curl_multi_perform(m, &mut running), CURLM_OK, "nothing new");
        assert!(curl_multi_info_read(m, &mut left).is_null());
        assert_eq!(curl_multi_remove_handle(m, a), CURLM_OK);
        assert_eq!(curl_multi_cleanup(m), CURLM_OK);
        curl_easy_cleanup(a);
        curl_easy_cleanup(b);
        assert_eq!(size_of::<Message>(), 24);
    }

    #[test]
    fn lists_escapes_and_urls_work() {
        let list = curl_slist_append(std::ptr::null_mut(), c"Accept: */*".as_ptr());
        let list = curl_slist_append(list, c"X-Two: 2".as_ptr());
        unsafe {
            assert_eq!(text((*list).data).unwrap().to_bytes(), b"Accept: */*");
            assert_eq!(text((*(*list).next).data).unwrap().to_bytes(), b"X-Two: 2");
        }
        curl_slist_free_all(list);

        assert_eq!(taken(curl_easy_escape(std::ptr::null_mut(), c"a b/é".as_ptr(), 0)), "a%20b%2F%C3%A9");
        let mut n = 0;
        assert_eq!(taken(curl_easy_unescape(std::ptr::null_mut(), c"a%20b%2f".as_ptr(), 0, &mut n)), "a b/");
        assert_eq!(n, 4);

        let u = curl_url();
        let input = c"https://user:pw@example.com:8443/a/b?q=1#top";
        assert_eq!(curl_url_set(u, URL, input.as_ptr(), 0), CURLUE_OK);
        let get = |what| {
            let mut out = std::ptr::null_mut();
            (curl_url_get(u, what, &mut out, 0), (!out.is_null()).then(|| taken(out)))
        };
        assert_eq!(get(5), (CURLUE_OK, Some("example.com".into())));
        assert_eq!(get(6), (CURLUE_OK, Some("8443".into())));
        assert_eq!(get(8), (CURLUE_OK, Some("q=1".into())));
        assert_eq!(get(URL), (CURLUE_OK, Some(input.to_str().unwrap().into())));
        assert_eq!(curl_url_set(u, 6, std::ptr::null(), 0), CURLUE_OK);
        assert_eq!(get(6), (15, None), "CURLUE_NO_PORT");
        assert_eq!(curl_url_set(u, URL, c"not a url".as_ptr(), 0), CURLUE_MALFORMED_INPUT);
        assert_eq!(get(42).0, CURLUE_UNKNOWN_PART);
        curl_url_cleanup(u);

        let info = unsafe { &*curl_version_info(5) };
        assert_eq!(text(info.version).unwrap().to_bytes(), b"7.76.0");
        assert_eq!(text(unsafe { *info.protocols }).unwrap().to_bytes(), b"http");
    }
}
