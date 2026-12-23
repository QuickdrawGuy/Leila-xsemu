#[cfg(not(test))]
#[allow(unused_macros)]
macro_rules! eprintln {
    ($($line:tt)*) => {{
        use ::std::io::Write as _;
        let _ = ::std::writeln!(::std::io::stderr().lock(), $($line)*);
    }};
}

#[cfg(feature = "tracy")]
#[doc(hidden)]
pub use tracy_client as __client;

pub const ON: bool = cfg!(feature = "tracy");

#[inline(always)]
pub fn connected() -> bool {
    #[cfg(feature = "tracy")]
    {
        tracy_client::Client::is_connected()
    }
    #[cfg(not(feature = "tracy"))]
    {
        false
    }
}

pub fn wait_for_profiler() {
    #[cfg(feature = "tracy")]
    {
        let Some(seconds) = parse_tracy_wait(std::env::var("LEILA_TRACY_WAIT").ok().as_deref()) else {
            return;
        };
        let started = std::time::Instant::now();
        eprintln!("tracy: waiting up to {seconds} s for a profiler on 127.0.0.1 (LEILA_TRACY_WAIT)");
        while !connected() && started.elapsed().as_secs_f64() < seconds {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        eprintln!(
            "tracy: {} after {:.1} s",
            if connected() { "profiler connected" } else { "no profiler" },
            started.elapsed().as_secs_f64()
        );
    }
}

#[cfg(any(feature = "tracy", test))]
fn parse_tracy_wait(value: Option<&str>) -> Option<f64> {
    value
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
}

#[cfg(test)]
mod tests {
    use super::parse_tracy_wait;

    #[test]
    fn parse_tracy_wait_reads_a_padded_number_and_defaults_to_none() {
        assert_eq!(parse_tracy_wait(None), None);
        assert_eq!(parse_tracy_wait(Some("30")), Some(30.0));
        assert_eq!(parse_tracy_wait(Some(" 30 ")), Some(30.0));
        assert_eq!(parse_tracy_wait(Some("30 ")), Some(30.0));
        assert_eq!(parse_tracy_wait(Some("0")), Some(0.0));
        assert_eq!(parse_tracy_wait(Some("1.5")), Some(1.5));
        assert_eq!(parse_tracy_wait(Some("soon")), None);
        assert_eq!(parse_tracy_wait(Some("")), None);
    }

    #[test]
    fn parse_tracy_wait_rejects_infinite_nan_and_negative_values() {
        assert_eq!(parse_tracy_wait(Some("inf")), None);
        assert_eq!(parse_tracy_wait(Some("NaN")), None);
        assert_eq!(parse_tracy_wait(Some("-1")), None);
    }
}

#[inline(always)]
pub fn fine() -> bool {
    #[cfg(feature = "tracy")]
    {
        use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
        static FINE: AtomicU8 = AtomicU8::new(0);
        match FINE.load(Relaxed) {
            0 => {
                let on = std::env::var_os("LEILA_TRACY_FINE").is_some_and(|v| v.to_str().is_some_and(|s| s.trim() == "1"));
                FINE.store(if on { 2 } else { 1 }, Relaxed);
                on
            }
            v => v == 2,
        }
    }
    #[cfg(not(feature = "tracy"))]
    {
        false
    }
}

#[cfg(feature = "tracy")]
pub type Location = tracy_client::SpanLocation;
#[cfg(not(feature = "tracy"))]
pub struct Location;

#[must_use = "a zone ends when it is dropped"]
pub struct Zone {
    #[cfg(feature = "tracy")]
    span: Option<tracy_client::Span>,
}

impl Zone {
    #[inline(always)]
    pub fn off() -> Zone {
        Zone {
            #[cfg(feature = "tracy")]
            span: None,
        }
    }

    #[inline(always)]
    pub fn at(location: &'static Location) -> Zone {
        #[cfg(feature = "tracy")]
        {
            if connected() {
                return Zone {
                    span: tracy_client::Client::running().map(|c| c.span(location, 0)),
                };
            }
        }
        let _ = location;
        Zone::off()
    }

    #[inline(always)]
    pub fn named(name: &str) -> Zone {
        #[cfg(feature = "tracy")]
        {
            if connected() {
                return Zone {
                    span: tracy_client::Client::running().map(|c| c.span_alloc(Some(name), "", "", 0, 0)),
                };
            }
        }
        let _ = name;
        Zone::off()
    }

    #[inline(always)]
    pub fn fine_at(location: &'static Location) -> Zone {
        if fine() { Zone::at(location) } else { Zone::off() }
    }

    #[inline(always)]
    pub fn on(&self) -> bool {
        #[cfg(feature = "tracy")]
        {
            self.span.is_some()
        }
        #[cfg(not(feature = "tracy"))]
        {
            false
        }
    }

    #[inline(always)]
    pub fn text(&self, text: std::fmt::Arguments<'_>) {
        #[cfg(feature = "tracy")]
        if let Some(span) = &self.span {
            let mut buffer = Text::default();
            let _ = std::fmt::Write::write_fmt(&mut buffer, text);
            span.emit_text(buffer.as_str());
        }
        #[cfg(not(feature = "tracy"))]
        let _ = text;
    }

    #[inline(always)]
    pub fn value(&self, value: u64) {
        #[cfg(feature = "tracy")]
        if let Some(span) = &self.span {
            span.emit_value(value);
        }
        #[cfg(not(feature = "tracy"))]
        let _ = value;
    }
}

#[cfg(feature = "tracy")]
struct Text {
    bytes: [u8; 255],
    len: usize,
}

#[cfg(feature = "tracy")]
impl Default for Text {
    fn default() -> Self {
        Text { bytes: [0; 255], len: 0 }
    }
}

#[cfg(feature = "tracy")]
impl Text {
    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }
}

#[cfg(feature = "tracy")]
impl std::fmt::Write for Text {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let room = self.bytes.len() - self.len;
        let mut take = s.len().min(room);
        while !s.is_char_boundary(take) {
            take -= 1;
        }
        self.bytes[self.len..self.len + take].copy_from_slice(&s.as_bytes()[..take]);
        self.len += take;
        Ok(())
    }
}

#[doc(hidden)]
#[inline(always)]
pub fn __unused(_: std::fmt::Arguments<'_>) {}

#[cfg(feature = "tracy")]
#[macro_export]
macro_rules! location {
    ($name:literal) => {
        $crate::__client::span_location!($name)
    };
}
#[cfg(not(feature = "tracy"))]
#[macro_export]
macro_rules! location {
    ($name:literal) => {
        &$crate::Location
    };
}

#[cfg(feature = "tracy")]
#[macro_export]
macro_rules! zone {
    ($name:literal) => {
        if $crate::connected() { $crate::Zone::at($crate::location!($name)) } else { $crate::Zone::off() }
    };
    ($name:literal, $($text:tt)+) => {{
        let zone = $crate::zone!($name);
        zone.text(format_args!($($text)+));
        zone
    }};
}
#[cfg(not(feature = "tracy"))]
#[macro_export]
macro_rules! zone {
    ($name:literal) => {
        $crate::Zone::off()
    };
    ($name:literal, $($text:tt)+) => {{
        if false {
            $crate::__unused(format_args!($($text)+));
        }
        $crate::Zone::off()
    }};
}

#[cfg(feature = "tracy")]
#[macro_export]
macro_rules! zone_fine {
    ($name:literal) => {
        if $crate::fine() { $crate::zone!($name) } else { $crate::Zone::off() }
    };
    ($name:literal, $($text:tt)+) => {
        if $crate::fine() { $crate::zone!($name, $($text)+) } else { $crate::Zone::off() }
    };
}
#[cfg(not(feature = "tracy"))]
#[macro_export]
macro_rules! zone_fine {
    ($($any:tt)+) => {
        $crate::zone!($($any)+)
    };
}

#[inline(always)]
pub fn frame_mark() {
    #[cfg(feature = "tracy")]
    if connected() {
        tracy_client::frame_mark();
    }
}

#[cfg(feature = "tracy")]
#[macro_export]
macro_rules! frame_mark_named {
    ($name:literal) => {
        if $crate::connected() {
            $crate::__client::secondary_frame_mark!($name);
        }
    };
}
#[cfg(not(feature = "tracy"))]
#[macro_export]
macro_rules! frame_mark_named {
    ($name:literal) => {};
}

#[cfg(feature = "tracy")]
#[macro_export]
macro_rules! plot {
    ($name:literal, $value:expr) => {
        if $crate::connected() {
            $crate::__client::plot!($name, ($value) as f64);
        }
    };
}
#[cfg(not(feature = "tracy"))]
#[macro_export]
macro_rules! plot {
    ($name:literal, $value:expr) => {
        if false {
            let _ = $value;
        }
    };
}

#[cfg(feature = "tracy")]
#[macro_export]
macro_rules! message {
    ($($text:tt)+) => {
        if $crate::connected() {
            $crate::__message(&format!($($text)+));
        }
    };
}
#[cfg(not(feature = "tracy"))]
#[macro_export]
macro_rules! message {
    ($($text:tt)+) => {
        if false {
            $crate::__unused(format_args!($($text)+));
        }
    };
}

#[cfg(feature = "tracy")]
#[doc(hidden)]
pub fn __message(text: &str) {
    if let Some(client) = tracy_client::Client::running() {
        client.message(text, 0);
    }
}

#[inline(always)]
pub fn thread_name(name: &str) {
    #[cfg(feature = "tracy")]
    if let Some(client) = tracy_client::Client::running() {
        client.set_thread_name(name);
    }
    #[cfg(not(feature = "tracy"))]
    let _ = name;
}

#[inline(always)]
pub fn title_thread_name(name: &str) {
    #[cfg(feature = "tracy")]
    {
        use std::cell::Cell;
        thread_local! {
            static ASKED: Cell<bool> = const { Cell::new(false) };
        }
        if ASKED.with(|a| a.replace(true)) {
            return;
        }
        if !described() {
            thread_name(name);
        }
    }
    #[cfg(not(feature = "tracy"))]
    let _ = name;
}

#[cfg(feature = "tracy")]
fn described() -> bool {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadDescription};
    let mut text = std::ptr::null_mut();
    unsafe {
        if GetThreadDescription(GetCurrentThread(), &mut text) < 0 || text.is_null() {
            return false;
        }
        let named = *text != 0;
        LocalFree(text.cast());
        named
    }
}

pub struct CardRow {
    #[cfg(feature = "tracy")]
    context: tracy_client::GpuContext,
    #[cfg(feature = "tracy")]
    next: std::sync::atomic::AtomicU16,
}

impl CardRow {
    pub fn new(name: &str, now: i64, tick_ns: f32) -> Option<CardRow> {
        #[cfg(feature = "tracy")]
        {
            let client = tracy_client::Client::running()?;
            let context = client.new_gpu_context(Some(name), tracy_client::GpuContextType::Direct3D12, now, tick_ns).ok()?;
            Some(CardRow { context, next: std::sync::atomic::AtomicU16::new(0) })
        }
        #[cfg(not(feature = "tracy"))]
        {
            let _ = (name, now, tick_ns);
            None
        }
    }

    #[inline(always)]
    pub fn sync(&self, now: i64) {
        #[cfg(feature = "tracy")]
        self.context.sync_gpu_time(now);
        #[cfg(not(feature = "tracy"))]
        let _ = now;
    }

    #[cfg(feature = "tracy")]
    fn id(&self) -> u16 {
        self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    #[inline(always)]
    pub fn begin(&self, name: &str, at: i64) {
        #[cfg(feature = "tracy")]
        {
            let id = self.id();
            self.context.begin_span_alloc(name, "", "", 0, id);
            self.context.upload_gpu_timestamp(id, at);
        }
        #[cfg(not(feature = "tracy"))]
        let _ = (name, at);
    }

    #[inline(always)]
    pub fn end(&self, at: i64) {
        #[cfg(feature = "tracy")]
        {
            let id = self.id();
            self.context.end_span(id);
            self.context.upload_gpu_timestamp(id, at);
        }
        #[cfg(not(feature = "tracy"))]
        let _ = at;
    }
}
