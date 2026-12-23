#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityKind {
    Heist,
    Robbery,
    GangStash,
    Mission,
    SideJob,
    Race,
    Minigame,
    Shop,
}

impl ActivityKind {
    pub const fn asset(self) -> &'static str {
        match self {
            Self::Heist => "act_heist",
            Self::Robbery => "act_robbery",
            Self::GangStash => "act_gang",
            Self::Mission => "act_mission",
            Self::SideJob => "act_sidejob",
            Self::Race => "act_race",
            Self::Minigame => "act_minigame",
            Self::Shop => "act_shop",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Heist => "Heist",
            Self::Robbery => "Robbery",
            Self::GangStash => "Gang stash",
            Self::Mission => "Story mission",
            Self::SideJob => "Side job",
            Self::Race => "Racing",
            Self::Minigame => "Minigame",
            Self::Shop => "Venue",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Activity {
    pub kind: ActivityKind,
    pub text: &'static str,
}

struct Rule {
    pattern: &'static str,
    exact: bool,
    kind: ActivityKind,
    text: &'static str,
}

const RULES: &[Rule] = &[
    Rule { pattern: "air_", exact: false, kind: ActivityKind::Heist, text: "Pulling an airport heist" },
    Rule { pattern: "ban_", exact: false, kind: ActivityKind::Heist, text: "Pulling a bank heist" },
    Rule { pattern: "art_", exact: false, kind: ActivityKind::Heist, text: "Pulling an art heist" },

    Rule { pattern: "rob_bank", exact: true, kind: ActivityKind::Robbery, text: "Robbing a bank" },
    Rule { pattern: "rob_boat", exact: true, kind: ActivityKind::Robbery, text: "Hijacking a boat" },
    Rule { pattern: "rob_veh", exact: true, kind: ActivityKind::Robbery, text: "Boosting a ride" },
    Rule { pattern: "rob_", exact: false, kind: ActivityKind::Robbery, text: "Pulling a robbery" },
    Rule { pattern: "robtr", exact: false, kind: ActivityKind::Robbery, text: "Pulling a robbery" },
    Rule { pattern: "atmrobbery", exact: true, kind: ActivityKind::Robbery, text: "Hitting an ATM" },

    Rule { pattern: "compound", exact: false, kind: ActivityKind::GangStash, text: "Hitting a gang stash" },

    Rule { pattern: "offroadracing", exact: true, kind: ActivityKind::Race, text: "Off-road racing" },
    Rule { pattern: "gellhornraceway", exact: false, kind: ActivityKind::Race, text: "Racing at the track" },
    Rule { pattern: "racing", exact: false, kind: ActivityKind::Race, text: "Racing" },

    Rule { pattern: "int_prolo", exact: true, kind: ActivityKind::Mission, text: "In the prologue" },
    Rule { pattern: "int_priso", exact: true, kind: ActivityKind::Mission, text: "Doing time" },
    Rule { pattern: "int_bank", exact: true, kind: ActivityKind::Mission, text: "Robbing a bank" },
    Rule { pattern: "sfh_taxi", exact: true, kind: ActivityKind::Mission, text: "Driving a cab" },
    Rule { pattern: "int_", exact: false, kind: ActivityKind::Mission, text: "On a story mission" },
    Rule { pattern: "ant_", exact: false, kind: ActivityKind::Mission, text: "On a story mission" },
    Rule { pattern: "bil_", exact: false, kind: ActivityKind::Mission, text: "On a story mission" },
    Rule { pattern: "clb_", exact: false, kind: ActivityKind::Mission, text: "On a story mission" },
    Rule { pattern: "coa_", exact: false, kind: ActivityKind::Mission, text: "On a story mission" },
    Rule { pattern: "dre_", exact: false, kind: ActivityKind::Mission, text: "On a story mission" },
    Rule { pattern: "fam_", exact: false, kind: ActivityKind::Mission, text: "On a story mission" },
    Rule { pattern: "fin_", exact: false, kind: ActivityKind::Mission, text: "In the finale" },
    Rule { pattern: "mny_", exact: false, kind: ActivityKind::Mission, text: "On a story mission" },
    Rule { pattern: "mtl_", exact: false, kind: ActivityKind::Mission, text: "On a story mission" },
    Rule { pattern: "incha", exact: true, kind: ActivityKind::Mission, text: "On a story mission" },
    Rule { pattern: "rumot", exact: true, kind: ActivityKind::Mission, text: "On a story mission" },

    Rule { pattern: "com_smglr", exact: false, kind: ActivityKind::SideJob, text: "Running contraband" },
    Rule { pattern: "com_rob", exact: false, kind: ActivityKind::SideJob, text: "Prepping a robbery" },
    Rule { pattern: "com_dlr", exact: false, kind: ActivityKind::SideJob, text: "Working a side job" },
    Rule { pattern: "com_", exact: false, kind: ActivityKind::SideJob, text: "On a contact mission" },
    Rule { pattern: "csc_", exact: false, kind: ActivityKind::SideJob, text: "On a side job" },
    Rule { pattern: "css_", exact: false, kind: ActivityKind::SideJob, text: "On a side job" },
    Rule { pattern: "cti_", exact: false, kind: ActivityKind::SideJob, text: "On a side job" },
    Rule { pattern: "ho_", exact: false, kind: ActivityKind::SideJob, text: "Hanging out" },
    Rule { pattern: "collehunt", exact: false, kind: ActivityKind::SideJob, text: "Hunting collectibles" },

    Rule { pattern: "minigolf", exact: false, kind: ActivityKind::Minigame, text: "Playing mini golf" },
    Rule { pattern: "golf", exact: false, kind: ActivityKind::Minigame, text: "Playing golf" },
    Rule { pattern: "pool", exact: true, kind: ActivityKind::Minigame, text: "Playing pool" },
    Rule { pattern: "bowling", exact: false, kind: ActivityKind::Minigame, text: "Bowling" },
    Rule { pattern: "basketball", exact: false, kind: ActivityKind::Minigame, text: "Playing basketball" },
    Rule { pattern: "shootingrange", exact: false, kind: ActivityKind::Minigame, text: "At the shooting range" },
    Rule { pattern: "arcadegame", exact: false, kind: ActivityKind::Minigame, text: "Playing the arcade" },
    Rule { pattern: "gym", exact: false, kind: ActivityKind::Minigame, text: "Working out" },
    Rule { pattern: "lockpicking", exact: false, kind: ActivityKind::Minigame, text: "Picking a lock" },
    Rule { pattern: "padhacking", exact: false, kind: ActivityKind::Minigame, text: "Hacking a keypad" },
    Rule { pattern: "hotwire", exact: false, kind: ActivityKind::Minigame, text: "Hotwiring a ride" },
    Rule { pattern: "largesafe", exact: false, kind: ActivityKind::Minigame, text: "Cracking a safe" },

    Rule { pattern: "ammunation", exact: false, kind: ActivityKind::Shop, text: "Shopping for gear" },
    Rule { pattern: "modshop", exact: false, kind: ActivityKind::Shop, text: "Customizing a ride" },
    Rule { pattern: "payandspray", exact: false, kind: ActivityKind::Shop, text: "At the respray shop" },
    Rule { pattern: "autorepairgarage", exact: false, kind: ActivityKind::Shop, text: "At the auto shop" },
    Rule { pattern: "ws_car_wash", exact: false, kind: ActivityKind::Shop, text: "At the car wash" },
    Rule { pattern: "barber", exact: false, kind: ActivityKind::Shop, text: "At the barbershop" },
    Rule { pattern: "tattoo", exact: false, kind: ActivityKind::Shop, text: "Getting inked" },
    Rule { pattern: "clothing", exact: false, kind: ActivityKind::Shop, text: "Shopping for clothes" },
    Rule { pattern: "clothesformal", exact: false, kind: ActivityKind::Shop, text: "Shopping for clothes" },
    Rule { pattern: "clothessports", exact: false, kind: ActivityKind::Shop, text: "Shopping for clothes" },
    Rule { pattern: "standaloneclothing", exact: false, kind: ActivityKind::Shop, text: "Shopping for clothes" },
    Rule { pattern: "shoe_", exact: false, kind: ActivityKind::Shop, text: "Shopping for shoes" },
    Rule { pattern: "nightclub", exact: false, kind: ActivityKind::Shop, text: "At the nightclub" },
    Rule { pattern: "strip_club", exact: false, kind: ActivityKind::Shop, text: "At the club" },
    Rule { pattern: "bartankard", exact: false, kind: ActivityKind::Shop, text: "At the bar" },
    Rule { pattern: "bar_", exact: false, kind: ActivityKind::Shop, text: "At the bar" },
    Rule { pattern: "bank_", exact: false, kind: ActivityKind::Shop, text: "At the bank" },
    Rule { pattern: "pawn", exact: false, kind: ActivityKind::Shop, text: "At the pawn shop" },
    Rule { pattern: "jewelry", exact: false, kind: ActivityKind::Shop, text: "At the jewelry store" },
    Rule { pattern: "electronics", exact: false, kind: ActivityKind::Shop, text: "At the electronics store" },
    Rule { pattern: "gasstation", exact: false, kind: ActivityKind::Shop, text: "At the gas station" },
    Rule { pattern: "convenience", exact: false, kind: ActivityKind::Shop, text: "Grabbing supplies" },
    Rule { pattern: "deli_", exact: false, kind: ActivityKind::Shop, text: "Grabbing a bite" },
    Rule { pattern: "foodtruck", exact: false, kind: ActivityKind::Shop, text: "At a food truck" },
    Rule { pattern: "fastfooddrivethru", exact: false, kind: ActivityKind::Shop, text: "At the drive-thru" },
    Rule { pattern: "juicebar", exact: false, kind: ActivityKind::Shop, text: "At the juice bar" },
    Rule { pattern: "liquor", exact: false, kind: ActivityKind::Shop, text: "At the liquor store" },
    Rule { pattern: "souvenir", exact: false, kind: ActivityKind::Shop, text: "At a souvenir shop" },
    Rule { pattern: "kiosk", exact: false, kind: ActivityKind::Shop, text: "Browsing a kiosk" },
];

#[allow(dead_code)]
pub fn lookup(script_name: &str) -> Option<Activity> {
    let trimmed = script_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lowered = trimmed.to_ascii_lowercase();
    let base = lowered.strip_suffix(".zscript").unwrap_or(&lowered);
    RULES
        .iter()
        .find(|r| if r.exact { base == r.pattern } else { base.starts_with(r.pattern) })
        .map(|r| Activity { kind: r.kind, text: r.text })
}

pub fn active() -> Option<Activity> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_every_activity_category() {
        let cases = [
            ("ban_final", ActivityKind::Heist, "Pulling a bank heist"),
            ("AIR_HACK.zscript", ActivityKind::Heist, "Pulling an airport heist"),
            ("rob_bank", ActivityKind::Robbery, "Robbing a bank"),
            ("atmrobbery", ActivityKind::Robbery, "Hitting an ATM"),
            ("compoundkoltstashhouse", ActivityKind::GangStash, "Hitting a gang stash"),
            ("offroadracing", ActivityKind::Race, "Off-road racing"),
            ("gellhornraceway", ActivityKind::Race, "Racing at the track"),
            ("int_prolo", ActivityKind::Mission, "In the prologue"),
            ("clb_party", ActivityKind::Mission, "On a story mission"),
            ("com_smglr_rp", ActivityKind::SideJob, "Running contraband"),
            ("csc_eco_whale", ActivityKind::SideJob, "On a side job"),
            ("minigolf", ActivityKind::Minigame, "Playing mini golf"),
            ("shootingrange_id_24_sg79967", ActivityKind::Minigame, "At the shooting range"),
            ("AMMUNATION_DN_09_SG10839", ActivityKind::Shop, "Shopping for gear"),
            ("payandspray_dn_27_sg96290", ActivityKind::Shop, "At the respray shop"),
            ("BAR_BK_02_SG96382", ActivityKind::Shop, "At the bar"),
        ];
        for (script, expected_kind, expected_text) in cases {
            assert_eq!(
                lookup(script),
                Some(Activity { kind: expected_kind, text: expected_text }),
                "script {script}"
            );
        }
        assert_eq!(lookup(""), None);
        assert_eq!(lookup("unknown_ambient_script"), None);
    }

    #[test]
    fn all_activity_assets_are_discord_safe() {
        for kind in [
            ActivityKind::Heist,
            ActivityKind::Robbery,
            ActivityKind::GangStash,
            ActivityKind::Mission,
            ActivityKind::SideJob,
            ActivityKind::Race,
            ActivityKind::Minigame,
            ActivityKind::Shop,
        ] {
            let key = kind.asset();
            assert!(!key.is_empty() && key.len() <= 32);
            assert!(key.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'));
        }
        assert_eq!(active(), None, "runtime script reader stays off until scrThread is verified");
    }
}
