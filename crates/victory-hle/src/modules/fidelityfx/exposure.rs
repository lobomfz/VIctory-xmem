//! Opt-in host upscaler exposure controls restored from upstream PR #442.
//! The default preserves the title's flags and dispatch constants.

use std::sync::OnceLock;

const AUTO_EXPOSURE: u32 = 0x20;
const PRE_EXPOSURE: usize = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Exposure {
    disable_auto: bool,
    pre: Option<f32>,
}

fn parse_auto(value: &str) -> Option<bool> {
    match value.trim() {
        "" | "1" => Some(false),
        "0" => Some(true),
        _ => None,
    }
}

fn parse_pre(value: &str) -> Result<Option<f32>, ()> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    value
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(Some)
        .ok_or(())
}

impl Exposure {
    pub(super) fn apply_flags(self, flags: &mut u32) {
        if self.disable_auto {
            *flags &= !AUTO_EXPOSURE;
        }
    }

    pub(super) fn apply_dispatch(self, settings: &mut [u32; 10]) {
        if let Some(pre) = self.pre {
            settings[PRE_EXPOSURE] = pre.to_bits();
        }
    }
}

pub(super) fn configured() -> Exposure {
    static EXPOSURE: OnceLock<Exposure> = OnceLock::new();
    *EXPOSURE.get_or_init(|| {
        let auto = std::env::var("VICTORY_FSR_AUTO_EXPOSURE").unwrap_or_default();
        let pre = std::env::var("VICTORY_FSR_PRE_EXPOSURE").unwrap_or_default();
        let disable_auto = parse_auto(&auto).unwrap_or_else(|| {
            tracing::warn!(value = %auto, "VICTORY_FSR_AUTO_EXPOSURE ignored; expected 0 or 1");
            false
        });
        let pre = parse_pre(&pre).unwrap_or_else(|()| {
            tracing::warn!(value = %pre, "VICTORY_FSR_PRE_EXPOSURE ignored; expected a finite positive number");
            None
        });
        tracing::debug!(disable_auto, ?pre, "FidelityFX exposure overrides");
        Exposure { disable_auto, pre }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_exposure_is_opt_in() {
        assert_eq!(parse_auto(""), Some(false));
        assert_eq!(parse_auto(" 1 "), Some(false));
        assert_eq!(parse_auto(" 0 "), Some(true));
        for value in ["true", "false", "2", "-1", "nan"] {
            assert_eq!(parse_auto(value), None);
        }
    }

    #[test]
    fn pre_exposure_rejects_nonpositive_and_nonfinite_values() {
        assert_eq!(parse_pre(""), Ok(None));
        assert_eq!(parse_pre(" 0.25 "), Ok(Some(0.25)));
        assert_eq!(parse_pre("1"), Ok(Some(1.0)));
        assert_eq!(parse_pre("2.5"), Ok(Some(2.5)));
        for value in ["0", "-0", "-1", "NaN", "inf", "-inf", "1e100", "bad"] {
            assert_eq!(parse_pre(value), Err(()));
        }
    }

    #[test]
    fn default_preserves_all_creation_and_dispatch_bits() {
        for flags in [0, 0x29, 0x2b, u32::MAX] {
            let mut actual = flags;
            Exposure::default().apply_flags(&mut actual);
            assert_eq!(actual, flags);
        }
        let original = [1, 2, 3, 0x7fc00000, 5, 6, 7, 8, 9, 10];
        let mut settings = original;
        Exposure::default().apply_dispatch(&mut settings);
        assert_eq!(settings, original);
    }

    #[test]
    fn overrides_change_only_the_documented_fields() {
        let exposure = Exposure {
            disable_auto: true,
            pre: Some(0.25),
        };
        let mut flags = 0x29;
        exposure.apply_flags(&mut flags);
        assert_eq!(flags, 0x09);
        let mut flags = u32::MAX;
        exposure.apply_flags(&mut flags);
        assert_eq!(flags, u32::MAX & !AUTO_EXPOSURE);
        let mut settings = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
        exposure.apply_dispatch(&mut settings);
        assert_eq!(settings, [1, 2, 3, 0.25f32.to_bits(), 5, 6, 7, 8, 9, 10]);
    }

    #[test]
    fn overrides_are_independent() {
        let mut flags = 0x29;
        let mut settings = [0; 10];
        Exposure { disable_auto: false, pre: Some(0.25) }.apply_flags(&mut flags);
        Exposure { disable_auto: true, pre: None }.apply_dispatch(&mut settings);
        assert_eq!(flags, 0x29);
        assert_eq!(settings, [0; 10]);
    }
}
