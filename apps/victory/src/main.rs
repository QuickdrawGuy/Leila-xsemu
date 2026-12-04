// XSEmu requires a victory binary; compile Leila's original entry point.
// Leila's native warm command takes no game-directory argument, so this
// adapter does not advertise the incompatible generic pre-cache contract.
include!("../../../engine/apps/leila/src/main.rs");
