const IDLE_LDS_READS: &[u64] = include!("../src/emit/by_hash/idle_lds_reads.rs");

#[test]
fn cull_water_patches_calming_info_uses_idle_lds_guard() {
    assert!(IDLE_LDS_READS.contains(&0xcbf9b65f2249ba96));
}

#[test]
fn plane_shot_uses_idle_lds_guard() {
    assert!(IDLE_LDS_READS.contains(&0xbad01f53f53248e5));
}

#[test]
fn emit_static_sphere_uses_idle_lds_guard() {
    assert!(IDLE_LDS_READS.contains(&0x06cf47dbd76827cd));
}

#[test]
fn temporal_resolve_alpha_and_rt_classification_use_idle_lds_guard() {
    assert!(IDLE_LDS_READS.contains(&0x34992f2b65a789a5));
    assert!(IDLE_LDS_READS.contains(&0x67353810417f6c19));
}
