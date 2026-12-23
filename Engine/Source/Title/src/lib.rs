#[path = "Engine/hooks.rs"]
pub mod hooks;
#[path = "Engine/mips.rs"]
pub mod mips;
#[path = "Player/prompts/prompts.rs"]
pub mod prompts;
#[path = "Player/settings.rs"]
pub mod settings;
#[path = "Engine/sgd5.rs"]
pub mod sgd5;
#[path = "Engine/subrender.rs"]
pub mod subrender;

#[derive(Debug, Clone, Copy)]
pub struct KnownBuild {
    pub label: &'static str,
    pub blake3: &'static str,
    pub key_prompts: prompts::HookOffsets,
}

pub const SERIES_MASTER_HASH: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

pub const KNOWN_BUILDS: &[KnownBuild] = &[KnownBuild {
    label: "Xbox Series master",
    blake3: SERIES_MASTER_HASH,
    key_prompts: prompts::HookOffsets {
        movie_address_builder: prompts::PointerOffset(0x62f_3388),
        string_assign: prompts::CodeOffset(0xeb_ba60),
    },
}];

pub fn identify(blake3_hex: &str) -> Option<&'static KnownBuild> {
    KNOWN_BUILDS
        .iter()
        .find(|b| b.blake3.eq_ignore_ascii_case(blake3_hex))
}
