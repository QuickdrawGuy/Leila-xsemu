use leila_shader::ShaderError;
use leila_shader::gfx10;
use leila_shader::ir::{self, PARKED, Reg};

const S_ENDPGM: u32 = 0xBF81_0000;
const S_MOV_B64: u32 = 4;
const V_READFIRSTLANE_B32: u32 = 0x02;
const VOP3_READFIRSTLANE_B32: u32 = 0x180 + V_READFIRSTLANE_B32;
const V_CMP_EQ_U32: u32 = 0xC2;
const V_READLANE_B32: u32 = 0x360;
const V_WRITELANE_B32: u32 = 0x361;
const S_LOAD_DWORDX4: u32 = 2;
const S_LOAD_DWORDX8: u32 = 3;
const S_LOAD_DWORDX16: u32 = 4;
const NULL: u32 = 125;
const ZERO: u32 = 128;

const fn v(n: u32) -> u32 {
    256 + n
}

fn vop3(opcode: u32, vdst: u32, src0: u32, src1: u32) -> [u32; 2] {
    [0xD400_0000 | opcode << 16 | vdst, src1 << 9 | src0]
}

fn readlane(vdst: u32, src0: u32, lane: u32) -> [u32; 2] {
    vop3(V_READLANE_B32, vdst, src0, ZERO + lane)
}

fn writelane(vdst: u32, src0: u32, lane: u32) -> [u32; 2] {
    vop3(V_WRITELANE_B32, vdst, src0, ZERO + lane)
}

fn cmp_eq(vdst: u32) -> [u32; 2] {
    vop3(V_CMP_EQ_U32, vdst, v(0), v(2))
}

fn readfirstlane(vdst: u32) -> u32 {
    0x7E00_0000 | vdst << 17 | V_READFIRSTLANE_B32 << 9 | v(0)
}

fn s_mov_b64(sdst: u32) -> u32 {
    0xBE80_0000 | sdst << 16 | S_MOV_B64 << 8
}

fn s_load(opcode: u32, sdata: u32) -> [u32; 2] {
    [0xF400_0000 | opcode << 18 | sdata << 6, NULL << 25]
}

fn build(
    words: &[u32],
    listing: &[impl AsRef<str>],
    wave64: bool,
) -> Result<ir::Program, ShaderError> {
    let code: Vec<u8> = words
        .iter()
        .chain(&[S_ENDPGM])
        .flat_map(|w| w.to_le_bytes())
        .collect();
    let text: Vec<String> = gfx10::decode(&code)
        .unwrap()
        .iter()
        .map(|i| i.text(wave64))
        .collect();
    let mut want: Vec<&str> = listing.iter().map(AsRef::as_ref).collect();
    want.push("s_endpgm");
    assert_eq!(text, want);
    ir::build(&code, wave64, 8)
}

fn refused_at(at: usize, result: Result<ir::Program, ShaderError>) {
    match result {
        Err(ShaderError::Isa { offset, reason }) if offset == at => {
            assert_eq!(reason, "register range out of bounds");
        }
        other => panic!("expected the instruction at {at} refused, got {other:?}"),
    }
}

fn refused(result: Result<ir::Program, ShaderError>) {
    refused_at(0, result);
}

fn scalars(p: &ir::Program) -> Vec<u8> {
    let mut codes: Vec<u8> = p
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .flat_map(|i| i.reads.iter().chain(&i.writes))
        .filter_map(|r| match r.0 {
            Reg::S(c) => Some(c),
            _ => None,
        })
        .collect();
    codes.sort_unstable();
    codes.dedup();
    codes
}

#[test]
fn readlane_into_a_code_past_the_machines_is_refused() {
    refused(build(
        &readlane(200, v(0), 0),
        &["v_readlane_b32 exec_hi, v0, 0"],
        true,
    ));
}

#[test]
fn compare_into_codes_past_the_machines_is_refused_beside_a_lane_move() {
    let words = [writelane(1, 0, 0), cmp_eq(254)].concat();
    let listing = ["v_writelane_b32 v1, s0, 0", "v_cmp_eq_u32 exec_hi, v0, v2"];
    refused_at(8, build(&words, &listing, true));
}

#[test]
fn readlane_into_the_last_code_is_refused() {
    refused(build(
        &readlane(255, v(0), 0),
        &["v_readlane_b32 exec_hi, v0, 0"],
        true,
    ));
}

#[test]
fn vop3_readfirstlane_into_a_code_past_the_machines_is_refused() {
    refused(build(
        &vop3(VOP3_READFIRSTLANE_B32, 200, v(0), 0),
        &["v_readfirstlane_b32 exec_hi, v0"],
        true,
    ));
}

#[test]
fn compare_into_codes_past_the_machines_is_refused_alone() {
    refused(build(&cmp_eq(200), &["v_cmp_eq_u32 exec_hi, v0, v2"], true));
}

#[test]
fn readfirstlane_into_a_code_past_the_machines_is_refused() {
    refused(build(
        &[readfirstlane(200)],
        &["v_readfirstlane_b32 exec_hi, v0"],
        true,
    ));
}

#[test]
fn readlane_keeps_the_last_machine_code_and_refuses_the_next() {
    let listing = ["v_readlane_b32 exec_hi, v0, 0"];
    let p = build(&readlane(127, v(0), 0), &listing, true).unwrap();
    assert!(scalars(&p).contains(&127));
    refused(build(&readlane(128, v(0), 0), &listing, true));
}

#[test]
fn readfirstlane_keeps_the_last_machine_code_and_refuses_the_next() {
    let listing = ["v_readfirstlane_b32 exec_hi, v0"];
    let p = build(&[readfirstlane(127)], &listing, false).unwrap();
    assert!(scalars(&p).contains(&127));
    refused(build(&[readfirstlane(128)], &listing, false));
}

#[test]
fn wave32_compare_keeps_the_last_machine_code_and_refuses_the_next() {
    let listing = ["v_cmp_eq_u32 exec_hi, v0, v2"];
    let p = build(&cmp_eq(127), &listing, false).unwrap();
    assert!(scalars(&p).contains(&127));
    refused(build(&cmp_eq(128), &listing, false));
}

#[test]
fn wave64_compare_keeps_the_last_machine_codes_and_refuses_the_next() {
    let p = build(&cmp_eq(126), &["v_cmp_eq_u32 exec, v0, v2"], true).unwrap();
    assert!(scalars(&p).contains(&127));
    refused(build(&cmp_eq(127), &["v_cmp_eq_u32 exec_hi, v0, v2"], true));
}

#[test]
fn scalar_alu_keeps_the_last_machine_codes_and_refuses_a_range_past_them() {
    let listing = ["s_mov_b64 exec, s[0:1]"];
    let p = build(&[s_mov_b64(126)], &listing, false).unwrap();
    assert!(scalars(&p).contains(&127));
    refused(build(
        &[s_mov_b64(127)],
        &["s_mov_b64 exec_hi, s[0:1]"],
        false,
    ));
}

#[test]
fn scalar_alu_range_past_the_machines_codes_is_refused_beside_a_lane_move() {
    let words = [&[s_mov_b64(127)][..], &writelane(1, 0, 0)].concat();
    let listing = ["s_mov_b64 exec_hi, s[0:1]", "v_writelane_b32 v1, s0, 0"];
    refused(build(&words, &listing, false));
}

fn every_machine_code() -> (Vec<u32>, Vec<String>) {
    let mut words = Vec::new();
    let mut listing = Vec::new();
    for sdata in (0..112).step_by(16) {
        words.extend(s_load(S_LOAD_DWORDX16, sdata));
        listing.push(format!(
            "s_load_dwordx16 s[{sdata}:{}], s[0:1], null",
            sdata + 15
        ));
    }
    words.extend(s_load(S_LOAD_DWORDX8, 112));
    words.extend(s_load(S_LOAD_DWORDX4, 120));
    listing.push("s_load_dwordx8 ttmp[4:11], s[0:1], null".into());
    listing.push("s_load_dwordx4 ttmp[12:15], s[0:1], null".into());
    (words, listing)
}

#[test]
fn a_scalar_parked_past_the_machines_codes_is_kept() {
    let (mut words, mut listing) = every_machine_code();
    words.extend(writelane(1, 0, 0));
    words.extend(readlane(0, v(1), 0));
    listing.push("v_writelane_b32 v1, s0, 0".into());
    listing.push("v_readlane_b32 s0, v1, 0".into());
    let p = build(&words, &listing, false).unwrap();
    assert_eq!(scalars(&p).last(), Some(&PARKED));
}

#[test]
fn a_scalar_pair_parked_past_the_machines_codes_is_kept() {
    let (mut words, mut listing) = every_machine_code();
    words.extend(writelane(1, 0, 0));
    words.extend(writelane(1, 1, 1));
    words.extend(readlane(0, v(1), 0));
    words.extend(readlane(1, v(1), 1));
    listing.push("v_writelane_b32 v1, s0, 0".into());
    listing.push("v_writelane_b32 v1, s1, 1".into());
    listing.push("v_readlane_b32 s0, v1, 0".into());
    listing.push("v_readlane_b32 s1, v1, 1".into());
    let p = build(&words, &listing, true).unwrap();
    let pair = [Reg::S(PARKED), Reg::S(PARKED + 1)];
    let moves = p
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| {
            let regs: Vec<Reg> = i.writes.iter().chain(&i.reads).map(|r| r.0).collect();
            pair.iter().all(|r| regs.contains(r))
        })
        .count();
    assert_eq!(moves, 2, "the save and the restore each move the pair");
}

#[test]
fn scalars_parked_up_to_the_last_code_are_kept() {
    let (mut words, mut listing) = every_machine_code();
    let slots: Vec<(u32, u32)> = (0..64)
        .map(|lane| (1, lane))
        .chain((0..63).map(|lane| (2, lane)))
        .collect();
    for &(n, lane) in &slots {
        words.extend(writelane(n, 0, lane));
        listing.push(format!("v_writelane_b32 v{n}, s0, {lane}"));
    }
    for &(n, lane) in &slots {
        words.extend(readlane(0, v(n), lane));
        listing.push(format!("v_readlane_b32 s0, v{n}, {lane}"));
    }
    let p = build(&words, &listing, true).unwrap();
    let parked: Vec<u8> = scalars(&p).into_iter().filter(|&c| c >= PARKED).collect();
    assert_eq!(parked, (PARKED..=254).collect::<Vec<u8>>());
}
