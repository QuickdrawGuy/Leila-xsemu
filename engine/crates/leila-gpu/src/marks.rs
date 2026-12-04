use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList;
use windows::core::Interface;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_COPY_MARKS").is_some_and(|v| v == "1"))
}

pub(crate) struct Mark(Option<ID3D12GraphicsCommandList>);

pub(crate) fn copy(list: &impl Interface, what: &'static str) -> Mark {
    if !on() {
        return Mark(None);
    }
    let Ok(list) = list.cast::<ID3D12GraphicsCommandList>() else {
        return Mark(None);
    };
    let text = event_text(what);
    unsafe { list.BeginEvent(0, Some(text.as_ptr().cast()), 2 * text.len() as u32) };
    Mark(Some(list))
}

fn event_text(what: &str) -> Vec<u16> {
    what.encode_utf16().chain([0]).collect()
}

impl Drop for Mark {
    fn drop(&mut self) {
        if let Some(list) = &self.0 {
            unsafe { list.EndEvent() };
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_end_in_a_zero() {
        assert_eq!(super::event_text("ab"), vec![u16::from(b'a'), u16::from(b'b'), 0]);
        assert_eq!(super::event_text(""), vec![0]);
    }
}
