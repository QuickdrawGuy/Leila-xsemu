use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::PathBuf;

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn original_installer_unpacks_every_release_shader_and_its_metadata() {
    let expected: BTreeMap<String, String> = serde_json::from_str(include_str!(concat!(
        env!("OUT_DIR"),
        "/xsemu_shader_manifest.json"
    )))
    .unwrap();
    assert_eq!(expected.len(), 497);
    assert_eq!(
        expected.keys().filter(|n| n.ends_with(".dxil")).count(),
        425
    );
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let fixture =
        Fixture(std::env::temp_dir().join(format!("leila-assets-{}-{stamp}", std::process::id())));
    assert!(crate::engine::bundled());
    crate::engine::unpack(&fixture.0).unwrap();
    assert!(crate::engine::ready(&fixture.0));
    let shaders = crate::engine::dir(&fixture.0).join("shader-replace");
    for (relative, hash) in expected {
        let path = shaders.join(&relative);
        let bytes = std::fs::read(&path)
            .unwrap_or_else(|e| panic!("missing installed shader {}: {e}", path.display()));
        assert_eq!(format!("{:x}", Sha256::digest(bytes)), hash, "{relative}");
    }
    // An already-complete installation stays intact on the next launch.
    assert!(!crate::engine::unpack(&fixture.0).unwrap());
}
