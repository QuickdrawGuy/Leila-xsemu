use super::*;

const S_ENDPGM: u32 = 0xBF81_0000;

fn built(words: &[u32]) -> Program {
    built_on(words, true, true)
}

fn built_on(words: &[u32], wave64: bool, host_wave32: bool) -> Program {
    let mut words = words.to_vec();
    words.push(S_ENDPGM);
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    build_on(&code, wave64, 16, host_wave32).expect("ir::build")
}

fn branches_named(p: &Program, name: &str) -> usize {
    p.blocks
        .iter()
        .filter(|b| b.insts.last().is_some_and(|i| i.name() == name))
        .count()
}

fn far_early_out(extra: &[u32], work_at_end: bool) -> Program {
    let rest = [
        0x7E02_0281,
        0x3404_0082,
        0x38 << 26 | 0x1C << 18 | 1 << 12,
        0x80 << 24 | 2 << 16 | 1 << 8 | 2,
    ];
    let jump = [
        0xBE8E_1F00,
        0x800E_FF0E,
        4 * (4 + rest.len() as u32),
        0x820F_800F,
        0xBE80_200E,
    ];
    let mut words = vec![
        0x7D88_0000,
        0xBE8C_246A,
        0xBF89_0000 | (extra.len() + jump.len()) as u32,
    ];
    words.extend_from_slice(extra);
    words.extend_from_slice(&jump);
    words.extend_from_slice(&rest);
    if work_at_end {
        words.push(0x7E06_0281);
    }
    built(&words)
}

#[test]
fn a_far_early_out_is_left_out_by_both_stripped_forms() {
    let p = far_early_out(&[], false);
    assert_eq!(branches_named(&p, "s_cbranch_execnz"), 1);
    for gone in [false, true] {
        let forms = with_gone(gone, || {
            [
                ("early-outs", without_early_outs(&p)),
                ("skips", without_skips(&p, false)),
                ("deep", without_skips(&p, true)),
            ]
        });
        for (name, form) in forms {
            let form = form
                .unwrap_or_else(|| panic!("without {name}, gone {gone}: the far early-out stays"));
            assert_eq!(
                branches_named(&form, "s_cbranch_execnz"),
                0,
                "without {name}, gone {gone}"
            );
        }
    }
}

#[test]
fn what_follows_a_left_out_far_early_out_is_the_code_every_lane_runs() {
    let p = far_early_out(&[], false);
    let form = without_early_outs(&p).expect("left out");
    let stores = |p: &Program| {
        let store = |b: &Block| b.insts.iter().any(|i| i.name() == "buffer_store_dword");
        p.blocks.iter().position(store).expect("the store")
    };
    let b = stores(&form);
    assert!(form.blocks[b].preds.len() == 1, "reached by one way only");
    let before = form.blocks[b].preds[0];
    assert_eq!(form.blocks[before].exit, Exit::Jump(b));
    assert!(left(&form).is_empty());
}

#[test]
fn a_far_jump_that_does_work_is_not_an_early_out() {
    for (name, p) in [
        ("work in the jump", far_early_out(&[0xBE94_0385], false)),
        ("work at the target", far_early_out(&[], true)),
    ] {
        assert_eq!(branches_named(&p, "s_cbranch_execnz"), 1, "{name}");
        assert!(without_early_outs(&p).is_none(), "{name}");
        assert!(without_skips(&p, false).is_none(), "{name}");
        assert!(without_skips(&p, true).is_none(), "{name}");
    }
}

fn parked_across_an_inner_branch(then: u32) -> Program {
    let body = [
        0xBE96_0414,
        0xBF06_8001,
        0xBF85_0002,
        then,
        0xBF82_0001,
        0xBE98_0382,
        0xBE94_0416,
    ];
    let mut words = vec![
        0xBE94_0406,
        0x7D88_0000,
        0xBE8C_246A,
        0xBF88_0000 | body.len() as u32,
    ];
    words.extend_from_slice(&body);
    words.extend_from_slice(&[
        0xBEFE_040C,
        0x7E02_0214,
    ]);
    built(&words)
}

#[test]
fn a_skip_whose_scalars_pass_an_inner_branch_unchanged_is_left_out() {
    let p = parked_across_an_inner_branch(0xBE96_0314);
    assert_eq!(branches_named(&p, "s_cbranch_execz"), 1);
    assert!(without_skips(&p, false).is_none());
    let deep = without_skips(&p, true).expect("left out");
    assert_eq!(branches_named(&deep, "s_cbranch_execz"), 0);
}

#[test]
fn a_skip_whose_scalar_an_inner_branch_changes_is_kept() {
    let p = parked_across_an_inner_branch(0xBE96_0387);
    assert_eq!(branches_named(&p, "s_cbranch_execz"), 1);
    for gone in [false, true] {
        assert!(
            with_gone(gone, || without_skips(&p, false)).is_none(),
            "gone {gone}"
        );
        assert!(
            with_gone(gone, || without_skips(&p, true)).is_none(),
            "gone {gone}"
        );
    }
}

#[test]
fn a_skip_whose_scalars_pass_an_inner_branch_unchanged_is_left_out_as_a_mark_too() {
    let p = parked_across_an_inner_branch(0xBE96_0314);
    assert!(with_gone(true, || without_skips(&p, false)).is_none());
    let deep = with_gone(true, || without_skips(&p, true)).expect("left out");
    assert_eq!(left(&deep).len(), 1);
}

#[test]
fn a_stripped_region_only_leaks_exec_when_its_write_reaches_the_reader() {
    for (inside, outside, leaks) in [
        (0xBEFE_040C, 0xBE98_0382, true),
        (0xBE98_0382, 0xBEFE_040C, false),
    ] {
        let p = built(&[
            0x7D88_0000,
            0xBE8C_246A,
            0xBF88_0001,
            inside,
            outside,
            0x7E02_0281,
            0x7E04_0281,
        ]);
        let Exit::Branch { not_taken, .. } = p.blocks[0].exit else { panic!("branch") };
        let form = with_gone(true, || strip(&p, vec![(0, not_taken)])).unwrap();
        assert_eq!(left(&form).len(), 1);
        let st = crate::structure::structure(&form).unwrap();
        assert_eq!(st.leaks.contains(&0), leaks);
    }
}

fn a_loop_bounded_by_a_counter() -> Program {
    let words = [
        0x7D88_0000,
        0xBE8C_246A,
        0xBF88_0000 | 5,
        0x7E28_0501,
        0xBE95_0380,
        0x8015_8115,
        0xBF0A_1415,
        0xBF85_0000 | 0xFFFD,
        0xBEFE_040C,
    ];
    built(&words)
}

#[test]
fn a_skip_before_a_counted_loop_that_reads_a_lane_is_kept_even_as_a_mark() {
    let p = a_loop_bounded_by_a_counter();
    assert_eq!(branches_named(&p, "s_cbranch_execz"), 1);
    let plain = without_skips(&p, true);
    assert!(
        plain.is_none(),
        "the cautious half of the stall guard keeps it"
    );
    let marked = with_gone(true, || without_skips(&p, true));
    assert!(marked.is_none(), "marks do not open the guard");
    let (open, _) = without_stall_guard(|| without_skips(&p, true));
    assert!(open.is_some(), "the guard is what kept it");
}

fn writelane(n: u32, x: u32, lane: u32) -> Vec<u32> {
    vec![0xD761_0000 | n, (128 + lane) << 9 | x]
}

fn readlane(x: u32, n: u32, lane: u32) -> Vec<u32> {
    vec![0xD760_0000 | x, (128 + lane) << 9 | (256 + n)]
}

fn parked(words: &[Vec<u32>]) -> Program {
    built(&words.concat())
}

fn instructions<'a>(p: &'a Program, name: &str) -> Vec<&'a Inst> {
    p.blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.name() == name)
        .collect()
}

fn regs<T>(of: &[(Reg, T)]) -> Vec<Reg> {
    of.iter().map(|r| r.0).collect()
}

#[test]
fn a_pair_parked_in_lanes_that_hold_other_scalars_elsewhere_moves_as_a_pair() {
    let p = parked(&[
        writelane(10, 20, 4),
        writelane(10, 21, 5),
        vec![0x7E04_0281],
        readlane(22, 10, 4),
        readlane(23, 10, 5),
        writelane(10, 30, 4),
        readlane(31, 10, 4),
    ]);
    let wide = instructions(&p, "s_mov_b64");
    let [save, restore] = wide[..] else {
        panic!("one pair save and one pair restore: {} moves", wide.len())
    };
    assert_eq!(regs(&save.reads), [Reg::S(20), Reg::S(21)]);
    assert_eq!(regs(&restore.writes), [Reg::S(22), Reg::S(23)]);
    assert_eq!(regs(&restore.reads), regs(&save.writes));
    let narrow = instructions(&p, "s_mov_b32");
    let lone_save = narrow
        .iter()
        .find(|i| regs(&i.reads) == [Reg::S(30)])
        .expect("the save of s30");
    let lone_restore = narrow
        .iter()
        .find(|i| regs(&i.writes) == [Reg::S(31)])
        .expect("the restore into s31");
    assert_eq!(regs(&lone_restore.reads), regs(&lone_save.writes));
    assert!(
        regs(&lone_save.writes)
            .iter()
            .all(|r| !regs(&save.writes).contains(r))
    );
}

#[test]
fn a_pair_parked_for_a_wave32_program_stays_two_scalars() {
    let words = [
        writelane(10, 20, 4),
        writelane(10, 21, 5),
        vec![0x7E04_0281],
        readlane(22, 10, 4),
        readlane(23, 10, 5),
        writelane(10, 30, 4),
        readlane(31, 10, 4),
    ];
    let p = built_on(&words.concat(), false, true);
    assert!(instructions(&p, "s_mov_b64").is_empty());
    assert_eq!(instructions(&p, "s_mov_b32").len(), 6);
}

fn shape(p: &Program) -> Vec<String> {
    p.blocks
        .iter()
        .map(|b| {
            let insts: Vec<String> = b
                .insts
                .iter()
                .map(|i| {
                    format!(
                        "{:#x} {} {:?} <- {:?}",
                        i.machine.offset,
                        i.name(),
                        regs(&i.writes),
                        regs(&i.reads)
                    )
                })
                .collect();
            format!("{:?}: {}", b.exit, insts.join("; "))
        })
        .collect()
}

#[test]
fn a_pair_in_lanes_that_hold_other_scalars_stays_two_scalars_on_a_64_lane_host() {
    let words = [
        writelane(10, 20, 4),
        writelane(10, 21, 5),
        vec![0x7E04_0281],
        readlane(22, 10, 4),
        readlane(23, 10, 5),
        writelane(10, 30, 4),
        readlane(31, 10, 4),
    ]
    .concat();
    let p = built_on(&words, true, false);
    assert!(instructions(&p, "s_mov_b64").is_empty());
    let narrow = instructions(&p, "s_mov_b32");
    assert_eq!(narrow.len(), 6, "every parked scalar moves alone");
    let place = |from: u8| {
        let save = narrow.iter().find(|i| regs(&i.reads) == [Reg::S(from)]);
        regs(&save.expect("the save").writes)
    };
    let source = |to: u8| {
        let restore = narrow.iter().find(|i| regs(&i.writes) == [Reg::S(to)]);
        regs(&restore.expect("the restore").reads)
    };
    assert_eq!(source(22), place(20));
    assert_eq!(source(23), place(21));
    assert_eq!(source(31), place(30));
    assert_eq!(place(20), place(30), "lane 4 is one register");
    assert!(instructions(&p, "v_writelane_b32").is_empty());
    assert!(instructions(&p, "v_readlane_b32").is_empty());
}

#[test]
fn a_64_lane_host_keeps_the_pairs_it_had_and_no_web() {
    for pairs in [0, 3, 69] {
        let mut words: Vec<Vec<u32>> = Vec::new();
        for k in 0..pairs {
            let (v, lane) = (11 + k / 32, 2 * (k % 32));
            words.extend([
                writelane(v, 40, lane),
                writelane(v, 41, lane + 1),
                readlane(42, v, lane),
                readlane(43, v, lane + 1),
            ]);
        }
        words.extend([
            writelane(10, 20, 4),
            writelane(10, 21, 5),
            vec![0x7E04_0281],
            readlane(22, 10, 4),
            readlane(23, 10, 5),
            writelane(10, 30, 4),
            readlane(31, 10, 4),
        ]);
        let words = words.concat();
        let host64 = built_on(&words, true, false);
        assert_eq!(
            instructions(&host64, "s_mov_b64").len(),
            2 * pairs as usize,
            "{pairs} pairs"
        );
        assert_eq!(instructions(&host64, "s_mov_b32").len(), 6, "{pairs} pairs");
        let host32 = built_on(&words, true, true);
        assert_eq!(
            instructions(&host32, "s_mov_b64").len(),
            2 * pairs as usize + 2,
            "{pairs} pairs"
        );
        assert_eq!(
            shape(&built_on(&words, false, false)),
            shape(&built_on(&words, false, true)),
            "{pairs} pairs"
        );
    }
    let mut words: Vec<Vec<u32>> = (0..105)
        .step_by(2)
        .map(|n| vec![0xBE80_0380 | n << 16])
        .collect();
    for k in 0..70 {
        let (v, lane) = (11 + k / 32, 2 * (k % 32));
        words.extend([
            writelane(v, 40, lane),
            writelane(v, 41, lane + 1),
            readlane(42, v, lane),
            readlane(43, v, lane + 1),
        ]);
    }
    for v in [10, 14] {
        words.extend([
            writelane(v, 20, 4),
            writelane(v, 21, 5),
            vec![0x7E04_0281],
            readlane(22, v, 4),
            readlane(23, v, 5),
            writelane(v, 30, 4),
            readlane(31, v, 4),
        ]);
    }
    let words = words.concat();
    assert_eq!(
        shape(&built_on(&words, true, false)),
        shape(&built_on(&words, true, true))
    );
}

#[test]
fn a_parked_pair_another_save_or_restore_shares_stays_two_scalars() {
    let cases = [
        (
            "a lone restore of the lane",
            vec![
                writelane(10, 20, 4),
                writelane(10, 21, 5),
                readlane(22, 10, 4),
                readlane(23, 10, 5),
                readlane(24, 10, 4),
            ],
        ),
        (
            "another save of the lane on one path to the restore",
            vec![
                writelane(10, 20, 4),
                writelane(10, 21, 5),
                vec![0xBF06_8001, 0xBF85_0002],
                writelane(10, 30, 4),
                readlane(22, 10, 4),
                readlane(23, 10, 5),
            ],
        ),
    ];
    for (name, words) in cases {
        let p = parked(&words);
        assert!(instructions(&p, "s_mov_b64").is_empty(), "{name}");
        assert!(!instructions(&p, "s_mov_b32").is_empty(), "{name}");
    }
}

fn a_pair_among_fillers(fillers: u32) -> Program {
    let mut words = vec![
        writelane(10, 20, 4),
        writelane(10, 21, 5),
        vec![0x7E04_0281],
        readlane(22, 10, 4),
        readlane(23, 10, 5),
        writelane(10, 30, 4),
        readlane(31, 10, 4),
    ];
    for k in 0..fillers {
        let (v, lane) = (11 + k / 64, k % 64);
        words.push(writelane(v, 40, lane));
        words.push(readlane(41, v, lane));
    }
    parked(&words)
}

#[test]
fn a_pair_too_many_for_the_codes_left_leaves_the_others_moved_one_by_one() {
    let fits = a_pair_among_fillers(236);
    assert_eq!(
        instructions(&fits, "s_mov_b64").len(),
        2,
        "the pair still fits"
    );
    let tight = a_pair_among_fillers(237);
    assert!(instructions(&tight, "s_mov_b64").is_empty());
    assert_eq!(
        instructions(&tight, "s_mov_b32").len(),
        6 + 2 * 237,
        "every parked scalar moves alone"
    );
    let full = a_pair_among_fillers(239);
    assert!(instructions(&full, "s_mov_b64").is_empty());
    assert!(instructions(&full, "s_mov_b32").is_empty());
    assert_eq!(instructions(&full, "v_writelane_b32").len(), 3 + 239);
}

fn pairs_and_two_webs(pairs: u32) -> Program {
    let mut words: Vec<Vec<u32>> = (0..105)
        .step_by(2)
        .map(|n| vec![0xBE80_0380 | n << 16])
        .collect();
    for k in 0..pairs {
        let (v, lane) = (11 + k / 32, 2 * (k % 32));
        words.extend([
            writelane(v, 40, lane),
            writelane(v, 41, lane + 1),
            readlane(42, v, lane),
            readlane(43, v, lane + 1),
        ]);
    }
    for v in [10, 14] {
        words.extend([
            writelane(v, 20, 4),
            writelane(v, 21, 5),
            vec![0x7E04_0281],
            readlane(22, v, 4),
            readlane(23, v, 5),
            writelane(v, 30, 4),
            readlane(31, v, 4),
        ]);
    }
    parked(&words)
}

#[test]
fn webs_that_do_not_all_get_a_pair_keep_none() {
    let saves = |p: &Program| -> Vec<Vec<Reg>> {
        let wide = instructions(p, "s_mov_b64");
        let save = |i: &&&Inst| {
            let from = regs(&i.reads);
            from == [Reg::S(40), Reg::S(41)] || from == [Reg::S(20), Reg::S(21)]
        };
        wide.iter().filter(save).map(|i| regs(&i.writes)).collect()
    };
    let fits = pairs_and_two_webs(69);
    assert_eq!(instructions(&fits, "s_mov_b64").len(), 2 * 69 + 2 * 2);
    let mut places = saves(&fits);
    let n = places.len();
    assert_eq!(n, 69 + 2);
    places.sort_unstable();
    places.dedup();
    assert_eq!(places.len(), n, "each save has a register pair of its own");
    let short = pairs_and_two_webs(70);
    assert_eq!(
        instructions(&short, "s_mov_b64").len(),
        2 * 70,
        "only the pairs"
    );
    assert_eq!(instructions(&short, "s_mov_b32").len(), 53 + 2 * 6);
}

#[test]
fn repeated_registers_are_one_read_and_a_written_vgpr_reads_its_old_value() {
    let p = built(&[0x0600_0100]);
    let inst = &p.blocks[0].insts[0];
    assert_eq!(inst.name(), "v_add_f32");
    assert_eq!(
        regs(&inst.reads),
        [Reg::V(0), Reg::S(EXEC), Reg::S(EXEC + 1)],
        "one read of v0, then the wave's EXEC"
    );
    assert_eq!(regs(&inst.writes), [Reg::V(0)]);
}
