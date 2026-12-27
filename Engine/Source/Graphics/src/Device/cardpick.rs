use windows::Win32::Graphics::Dxgi::{
    DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter1, IDXGIFactory6,
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Named {
    Numbers(u32, u32),
    Part(String),
}

fn named(text: &str) -> Option<Named> {
    let text = text.trim();
    if text.is_empty() || text.eq_ignore_ascii_case("auto") {
        return None;
    }
    let hex = |t: &str| u32::from_str_radix(t.trim().trim_start_matches("0x"), 16).ok();
    let numbers = text.split_once(':').and_then(|(maker, card)| Some(Named::Numbers(hex(maker)?, hex(card)?)));
    Some(numbers.unwrap_or_else(|| Named::Part(text.to_uppercase())))
}

fn name_of(desc: &DXGI_ADAPTER_DESC1) -> String {
    let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
    String::from_utf16_lossy(&desc.Description[..end])
}

fn place(named: &Named, cards: &[Option<DXGI_ADAPTER_DESC1>]) -> Option<usize> {
    cards.iter().position(|card| {
        card.as_ref().is_some_and(|desc| {
            desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0
                && match named {
                    Named::Numbers(maker, card) => (desc.VendorId, desc.DeviceId) == (*maker, *card),
                    Named::Part(part) => name_of(desc).to_uppercase().contains(part),
                }
        })
    })
}

pub fn cards(factory: &IDXGIFactory6) -> Vec<IDXGIAdapter1> {
    let mut cards = Vec::new();
    while let Ok(card) = unsafe {
        factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(cards.len() as u32, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
    } {
        cards.push(card);
    }
    let Some(named) = std::env::var("LEILA_GRAPHICS_CARD").ok().as_deref().and_then(named) else { return cards };
    let descs: Vec<_> = cards.iter().map(|card| unsafe { card.GetDesc1() }.ok()).collect();
    let at = place(&named, &descs);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| match at.and_then(|at| descs[at].as_ref()) {
        Some(desc) => tracing::info!("graphics card asked for (LEILA_GRAPHICS_CARD): {}, tried first", name_of(desc)),
        None => tracing::warn!("LEILA_GRAPHICS_CARD: no card here is {named:?}; the system's order stands"),
    });
    if let Some(at) = at {
        cards[..=at].rotate_right(1);
    }
    cards
}

pub fn list() -> Vec<(String, String)> {
    let descs: Vec<_> = unsafe {
        let Ok(factory) = windows::Win32::Graphics::Dxgi::CreateDXGIFactory1::<IDXGIFactory6>() else { return Vec::new() };
        cards(&factory).iter().map(|card| card.GetDesc1().ok()).collect()
    };
    listed(&descs)
}

fn listed(cards: &[Option<DXGI_ADAPTER_DESC1>]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for desc in cards.iter().flatten().filter(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0) {
        let numbers = format!("{:04x}:{:04x}", desc.VendorId, desc.DeviceId);
        if !out.iter().any(|(known, _)| *known == numbers) {
            out.push((numbers, name_of(desc)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(maker: u32, id: u32, name: &str, software: bool) -> Option<DXGI_ADAPTER_DESC1> {
        let mut desc = DXGI_ADAPTER_DESC1 { VendorId: maker, DeviceId: id, ..Default::default() };
        for (to, from) in desc.Description.iter_mut().zip(name.encode_utf16()) {
            *to = from;
        }
        if software {
            desc.Flags = DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32;
        }
        Some(desc)
    }

    #[test]
    fn a_card_is_named_by_its_numbers_or_a_part_of_its_name() {
        assert_eq!([named(""), named("  "), named("Auto")], [None, None, None]);
        assert_eq!(named(" 10DE:0x1f06 "), Some(Named::Numbers(0x10de, 0x1f06)));
        assert_eq!(named("rtx 4070"), Some(Named::Part("RTX 4070".into())));
        assert_eq!(named("x:y"), Some(Named::Part("X:Y".into())));
    }

    #[test]
    fn the_list_names_each_card_once_and_no_software_one() {
        let cards = [
            card(0x10de, 0x1f06, "NVIDIA GeForce RTX 2060 SUPER", false),
            None,
            card(0x1414, 0x8c, "Microsoft Basic Render Driver", true),
            card(0x10de, 0x1f06, "NVIDIA GeForce RTX 2060 SUPER", false),
        ];
        assert_eq!(listed(&cards), [("10de:1f06".to_owned(), "NVIDIA GeForce RTX 2060 SUPER".to_owned())]);
    }

    #[test]
    fn the_first_card_that_fits_is_taken_and_never_a_software_one() {
        let cards = [
            card(0x10de, 0x2786, "NVIDIA GeForce RTX 4070", false),
            None,
            card(0x1414, 0x8c, "Microsoft Basic Render Driver", true),
            card(0x1002, 0x164e, "AMD Radeon(TM) Graphics", false),
        ];
        let at = |text: &str| place(&named(text).unwrap(), &cards);
        assert_eq!(at("radeon"), Some(3));
        assert_eq!(at("1002:164e"), Some(3));
        assert_eq!(at("10de:2786"), Some(0));
        assert_eq!(at("basic render"), None);
        assert_eq!(at("1414:8c"), None);
        assert_eq!(at("Arc"), None);
    }
}
