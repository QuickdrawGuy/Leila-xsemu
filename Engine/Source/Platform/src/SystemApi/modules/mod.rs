#[path = "AudioVideo/apu.rs"]
pub mod apu;
#[path = "AudioVideo/audio.rs"]
pub mod audio;
#[path = "AudioVideo/bink.rs"]
pub mod bink;
#[path = "Devices/d3d12x.rs"]
pub mod d3d12x;
#[path = "Devices/display.rs"]
pub mod display;
#[path = "AudioVideo/dsp/dsp.rs"]
pub mod dsp;
#[path = "Data/dstorage/dstorage.rs"]
pub mod dstorage;
#[path = "Data/files/files.rs"]
pub mod files;
#[path = "Devices/gameinput/gameinput.rs"]
pub mod gameinput;
#[path = "Platform/kernel.rs"]
pub mod kernel;
#[path = "Platform/lifecycle.rs"]
pub mod lifecycle;
#[path = "AudioVideo/media.rs"]
pub mod media;
#[path = "Services/net.rs"]
pub mod net;
#[path = "Platform/placement/placement.rs"]
pub mod placement;
#[path = "AudioVideo/soundlean.rs"]
mod soundlean;
#[path = "AudioVideo/speech.rs"]
pub mod speech;
#[path = "Data/storage.rs"]
pub mod storage;
#[path = "Platform/theme.rs"]
pub mod theme;
#[path = "Platform/waits.rs"]
pub mod waits;
#[path = "Platform/xasync.rs"]
pub mod xasync;
#[path = "Devices/xg.rs"]
pub mod xg;
#[path = "Services/xgame.rs"]
pub mod xgame;
#[path = "Services/xgameruntime.rs"]
pub mod xgameruntime;
#[path = "Data/xgamesave.rs"]
pub mod xgamesave;
#[path = "Services/xgameui.rs"]
pub mod xgameui;
#[path = "Platform/xmem/xmem.rs"]
pub mod xmem;
#[path = "Services/xnetworking.rs"]
pub mod xnetworking;
#[path = "Data/xpackage.rs"]
pub mod xpackage;
#[path = "Services/xstore.rs"]
pub mod xstore;
#[path = "Platform/xsystem.rs"]
pub mod xsystem;
#[path = "Services/xuser.rs"]
pub mod xuser;

use crate::HleModule;

pub(crate) fn all() -> Vec<HleModule> {
    let late = xmem::late::may();
    if late {
        xmem::late::install();
    }
    all_with(xmem::report_title_memory() || late)
}

pub(crate) fn all_with(title_memory: bool) -> Vec<HleModule> {
    let mut all = vec![
        kernel::module(),
        xgameruntime::module(),
        gameinput::module(),
        d3d12x::module(),
        audio::module(),
        dsp::module(),
        xg::module(),
        apu::module(),
        media::module(),
        dstorage::module(),
        files::module(),
        lifecycle::module(),
        net::module(),
        placement::module(),
        waits::module(),
        xmem::module(),
        xsystem::module(),
    ];
    if title_memory {
        all.push(xmem::release_module());
    }
    all
}

pub(crate) fn trainer() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        trainer_said(std::env::var_os("LEILA_TRAINER").as_deref())
            || trainer_said(std::env::var_os("DARNER_TRAINER").as_deref())
    })
}

fn trainer_said(value: Option<&std::ffi::OsStr>) -> bool {
    value
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|v| v.trim() == "1")
}

#[cfg(test)]
#[test]
fn the_trainer_switch_ignores_surrounding_whitespace() {
    use std::ffi::OsStr;
    for on in ["1", "1 ", " 1", "1\r\n"] {
        assert!(trainer_said(Some(OsStr::new(on))), "{on:?} turns it on");
    }
    for off in ["0", "", " ", "10", "on"] {
        assert!(
            !trainer_said(Some(OsStr::new(off))),
            "{off:?} leaves it off"
        );
    }
    assert!(!trainer_said(None));
}
