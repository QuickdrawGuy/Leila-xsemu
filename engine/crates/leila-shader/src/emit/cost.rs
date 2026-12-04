use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rewrite {
    MinMaxNonzero = 1,
    Med3Clamp = 2,
    LegacyMulForms = 4,
}

#[cfg(test)]
pub(crate) const ALL: u32 = 7;

const SWITCHES: [(Rewrite, &str); 3] = [
    (Rewrite::MinMaxNonzero, "LEILA_MINMAX_NONZERO"),
    (Rewrite::Med3Clamp, "LEILA_MED3_CLAMP"),
    (Rewrite::LegacyMulForms, "LEILA_LEGACY_MUL_FORMS"),
];

const OFF_BY_DEFAULT: u32 = Rewrite::LegacyMulForms as u32;

fn from_environment() -> u32 {
    from_values(|name| std::env::var_os(name))
}

fn from_values(get: impl Fn(&str) -> Option<std::ffi::OsString>) -> u32 {
    SWITCHES
        .iter()
        .filter(|(r, name)| {
            let v = get(name);
            if OFF_BY_DEFAULT & *r as u32 != 0 { v.is_some_and(|v| v == "1") } else { v.is_none_or(|v| v != "0") }
        })
        .fold(0, |set, (r, _)| set | *r as u32)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LegacyForm {
    Tested,
    Plain,
    PlusZero,
}

pub(crate) fn legacy_mul_form(on: bool, same: bool, constant: Option<f32>) -> LegacyForm {
    if !on {
        return LegacyForm::Tested;
    }
    if same {
        return LegacyForm::Plain;
    }
    match constant {
        Some(k) if k.is_finite() && k.abs() > 1.0 => LegacyForm::PlusZero,
        _ => LegacyForm::Tested,
    }
}

pub(crate) fn on(r: Rewrite) -> bool {
    #[cfg(test)]
    if let Some(set) = FOR_TEST.get() {
        return set & r as u32 != 0;
    }
    static SET: OnceLock<u32> = OnceLock::new();
    *SET.get_or_init(from_environment) & r as u32 != 0
}

#[cfg(test)]
thread_local! {
    static FOR_TEST: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn with<R>(set: u32, f: impl FnOnce() -> R) -> R {
    let old = FOR_TEST.replace(Some(set));
    let r = f();
    FOR_TEST.set(old);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_rewrite_has_a_switch_in_the_fingerprint() {
        for (r, name) in SWITCHES {
            assert!(
                env!("LEILA_SHADER_SWITCHES").split(',').any(|n| n == name),
                "{r:?}: {name}"
            );
        }
        let all = SWITCHES.iter().fold(0, |s, (r, _)| s | *r as u32);
        assert_eq!(all, ALL);
    }

    #[test]
    fn the_rewrites_are_on_unless_a_switch_says_0() {
        assert_eq!(from_environment(), ALL & !OFF_BY_DEFAULT);
        let one = |name: &str| (name == "LEILA_LEGACY_MUL_FORMS").then(|| std::ffi::OsString::from("1"));
        assert_eq!(from_values(one), ALL);
        let zero = |name: &str| (name == "LEILA_LEGACY_MUL_FORMS").then(|| std::ffi::OsString::from("0"));
        assert_eq!(from_values(zero), ALL & !OFF_BY_DEFAULT);
        with(Rewrite::Med3Clamp as u32, || {
            assert!(on(Rewrite::Med3Clamp));
            assert!(!on(Rewrite::MinMaxNonzero));
        });
        with(0, || assert!(!on(Rewrite::Med3Clamp)));
        with(ALL, || assert!(on(Rewrite::MinMaxNonzero)));
    }

    #[test]
    fn legacy_forms_only_where_exact() {
        use LegacyForm::*;
        assert_eq!(legacy_mul_form(false, true, Some(2.0)), Tested);
        assert_eq!(legacy_mul_form(true, true, None), Plain);
        assert_eq!(legacy_mul_form(true, false, Some(1.0)), Tested);
        assert_eq!(legacy_mul_form(true, false, Some(-1.0)), Tested);
        assert_eq!(legacy_mul_form(true, false, Some(1.000_000_1)), PlusZero);
        assert_eq!(legacy_mul_form(true, false, Some(-255.0)), PlusZero);
        assert_eq!(legacy_mul_form(true, false, Some(0.5)), Tested);
        assert_eq!(legacy_mul_form(true, false, Some(0.0)), Tested);
        assert_eq!(legacy_mul_form(true, false, Some(f32::INFINITY)), Tested);
        assert_eq!(legacy_mul_form(true, false, Some(f32::NAN)), Tested);
        assert_eq!(legacy_mul_form(true, false, None), Tested);
    }
}
