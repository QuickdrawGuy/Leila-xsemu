use leila_shader::{
    HwStage, RootType,
    emit::{HostShader, USER_GROUP_BASE, UserData, promote},
};

const HASH: &str = "f41afb810c1e29c6";
static DIRECT: &[u8] = include_bytes!("water-direct.dxil");

fn enabled(amd: bool, setting: Option<&str>) -> bool {
    amd && matches!(setting, None | Some("1"))
}

fn arguments_match(data: &[UserData]) -> bool {
    let [table, group, row, views @ ..] = data else {
        return false;
    };
    if *table
        != (UserData {
            index: 5,
            slot: 1,
            root: RootType::Table,
            dword: 0,
        })
        || *group
            != (UserData {
                index: 10,
                slot: 0,
                root: RootType::Other(USER_GROUP_BASE),
                dword: 0,
            })
        || (row.index, row.slot, row.dword, promote::cbv_index(row)) != (11, 1, 64, Some(0))
        || views.len() != 8
    {
        return false;
    }
    views.iter().enumerate().all(|(i, u)| {
        let class = if i < 4 {
            promote::Class::Texture
        } else {
            promote::Class::Image
        };
        (u.index, u.slot, u.dword) == (0, 1, i as u32 * 8) && promote::direct(u) == Some((class, 64 + i as u8))
    })
}

fn fits(s: &HostShader) -> bool {
    s.stage == HwStage::Cs
        && s.dxil.starts_with(b"DXBC")
        && s.root_cbvs == [128]
        && s.root_srvs == [252, 253]
        && s.root_uavs.is_empty()
        && s.root_indexed_views.is_empty()
        && s.samplers.is_empty()
        && s.static_samplers.is_empty()
        && s.half_views.is_empty()
        && s.slot_views == [(1, 0), (1, 1), (1, 2), (1, 3), (1, 4), (1, 5), (1, 6), (1, 7)]
        && arguments_match(&s.user_data)
}

pub(super) fn apply(hash: &str, stage: &str, direct: bool, replaced: bool, shader: &mut HostShader) -> bool {
    if hash != HASH
        || stage != "compute"
        || !enabled(
            leila_shader::emit::host_amd(),
            std::env::var("LEILA_WATER_DIRECT").ok().as_deref(),
        )
    {
        return false;
    }
    if !direct || replaced {
        tracing::warn!(
            direct,
            replaced,
            "water: skipped (requires direct bindings and no existing override)"
        );
        return false;
    }
    if !fits(shader) {
        tracing::warn!(
            len = shader.dxil.len(), cbvs = ?shader.root_cbvs, srvs = ?shader.root_srvs,
            uavs = ?shader.root_uavs, user_data = ?shader.user_data, slots = ?shader.slot_views,
            "water: direct program left out, incompatible binding layout ({HASH})"
        );
        return false;
    }
    tracing::info!(
        original_len = shader.dxil.len(),
        "water: direct typed binning active ({HASH})"
    );
    shader.dxil = DIRECT.to_vec();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actual_vendor_and_explicit_opt_out_win() {
        assert!(enabled(true, None));
        assert!(enabled(true, Some("1")));
        for setting in [Some("0"), Some("off"), Some("invalid")] {
            assert!(!enabled(true, setting));
        }
        for setting in [None, Some("1"), Some("0")] {
            assert!(!enabled(false, setting));
        }
    }

    #[test]
    fn fixed_registers_require_the_captured_argument_mapping() {
        let mut data = vec![
            UserData {
                index: 5,
                slot: 1,
                root: RootType::Table,
                dword: 0,
            },
            UserData {
                index: 10,
                slot: 0,
                root: RootType::Other(260),
                dword: 0,
            },
            UserData {
                index: 11,
                slot: 1,
                root: RootType::Other(416),
                dword: 64,
            },
        ];
        for (i, code) in [960, 961, 962, 963, 1028, 1029, 1030, 1031].into_iter().enumerate() {
            data.push(UserData {
                index: 0,
                slot: 1,
                root: RootType::Other(code),
                dword: i as u32 * 8,
            });
        }
        assert!(arguments_match(&data));
        for i in 0..data.len() {
            let mut bad = data.clone();
            bad[i].dword += 1;
            assert!(!arguments_match(&bad));
            assert!(!arguments_match(&data[..i]));
        }
        data[3].root = data[4].root;
        assert!(!arguments_match(&data));
    }

    #[test]
    fn the_direct_program_is_a_whole_container() {
        assert_eq!(&DIRECT[..4], b"DXBC");
        assert_eq!(
            u32::from_le_bytes(DIRECT[24..28].try_into().unwrap()) as usize,
            DIRECT.len()
        );
    }
}
