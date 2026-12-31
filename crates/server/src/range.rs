//! Parsing of a single HTTP byte range.

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ByteRange {
    pub(crate) start: u64,
    pub(crate) end: u64,
}

/// Returns an inclusive range, or `None` for an invalid or unsatisfiable range.
pub(crate) fn parse_range(value: &str, length: u64) -> Option<ByteRange> {
    if length == 0 {
        return None;
    }
    let spec = value.strip_prefix("bytes=")?;
    let (start, end) = spec.split_once('-')?;
    if spec.contains(',') || (start.is_empty() && end.is_empty()) {
        return None;
    }
    fn number(s: &str) -> Option<u64> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    }
    if start.is_empty() {
        let suffix = number(end)?;
        if suffix == 0 {
            return None;
        }
        return Some(ByteRange {
            start: length.saturating_sub(suffix),
            end: length - 1,
        });
    }
    let start = number(start)?;
    if start >= length {
        return None;
    }
    let end = if end.is_empty() {
        length - 1
    } else {
        number(end)?.min(length - 1)
    };
    (end >= start).then_some(ByteRange { start, end })
}

#[cfg(test)]
mod tests {
    use super::{ByteRange, parse_range};

    #[test]
    fn parses_ranges_at_start_middle_and_end() {
        assert_eq!(
            parse_range("bytes=0-9", 100),
            Some(ByteRange { start: 0, end: 9 })
        );
        assert_eq!(
            parse_range("bytes=30-39", 100),
            Some(ByteRange { start: 30, end: 39 })
        );
        assert_eq!(
            parse_range("bytes=90-", 100),
            Some(ByteRange { start: 90, end: 99 })
        );
        assert_eq!(
            parse_range("bytes=-10", 100),
            Some(ByteRange { start: 90, end: 99 })
        );
        assert_eq!(
            parse_range("bytes=95-999", 100),
            Some(ByteRange { start: 95, end: 99 })
        );
        assert_eq!(
            parse_range("bytes=-999", 100),
            Some(ByteRange { start: 0, end: 99 })
        );
    }

    #[test]
    fn rejects_invalid_and_unsatisfiable_ranges() {
        for value in [
            "bytes=100-",
            "bytes=2-1",
            "bytes=-0",
            "bytes=-",
            "bytes=0-1,3-4",
            "bytes=+1-2",
            "items=0-1",
            "bytes=18446744073709551616-",
        ] {
            assert_eq!(parse_range(value, 100), None, "{value}");
        }
        assert_eq!(parse_range("bytes=0-0", 0), None);
    }
}
