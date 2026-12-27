use runelink_types::asset::{AssetLimit, format_size};

/// A limit in bytes, or none for the word that resets it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitArg(pub Option<u64>);

impl LimitArg {
    pub fn parse(input: &str, reset: &str) -> Result<Self, String> {
        if input == reset {
            return Ok(Self(None));
        }
        let digits = input.trim_end_matches(|c: char| !c.is_ascii_digit());
        let unit = match input[digits.len()..].trim() {
            "" => Some(1),
            "KiB" => Some(1 << 10),
            "MiB" => Some(1 << 20),
            "GiB" => Some(1 << 30),
            _ => None,
        };
        digits
            .parse::<u64>()
            .ok()
            .zip(unit)
            .and_then(|(count, unit)| count.checked_mul(unit))
            .map(|bytes| Self(Some(bytes)))
            .ok_or_else(|| {
                format!(
                    "expected a whole number of bytes, KiB, MiB, or GiB, such \
                     as 500MiB, or \"{reset}\""
                )
            })
    }
}

pub fn limit_label(limit: AssetLimit) -> String {
    let size = format_size(limit.bytes);
    match limit.is_default {
        true => format!("{size} (default)"),
        false => size,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_are_sizes_or_reset() {
        let parse = |input: &str| LimitArg::parse(input, "default").ok();
        assert_eq!(parse("default"), Some(LimitArg(None)));
        assert_eq!(parse("0"), Some(LimitArg(Some(0))));
        assert_eq!(parse("5 GiB"), Some(LimitArg(Some(5 << 30))));
        for invalid in
            ["", "none", "MiB", "-1", "1.5GiB", "5GB", "99999999999GiB"]
        {
            assert_eq!(parse(invalid), None, "{invalid}");
        }
    }
}
