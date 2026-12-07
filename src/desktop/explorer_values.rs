use ethers::types::U256;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct InvalidWei;

pub(super) fn parse_wei(raw: &str) -> Result<U256, InvalidWei> {
    if let Some(hex) = raw.strip_prefix("0x") {
        if hex.is_empty() || hex.len() > 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(InvalidWei);
        }
        U256::from_str_radix(hex, 16).map_err(|_| InvalidWei)
    } else {
        if raw.is_empty() || raw.len() > 78 || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(InvalidWei);
        }
        U256::from_dec_str(raw).map_err(|_| InvalidWei)
    }
}

pub(super) fn format_ether(wei: U256) -> String {
    let digits = wei.to_string();
    if digits.len() <= 18 {
        let fraction = format!("{digits:0>18}");
        let fraction = fraction.trim_end_matches('0');
        return if fraction.is_empty() {
            "0".into()
        } else {
            format!("0.{fraction}")
        };
    }
    let (whole, fraction) = digits.split_at(digits.len() - 18);
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        whole.to_string()
    } else {
        format!("{whole}.{fraction}")
    }
}

pub(super) fn format_wei_value(value: &Value) -> Option<String> {
    value.as_str().and_then(|raw| parse_wei(raw).ok()).map(format_ether)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReceiptObservation<'a> {
    PendingTransaction,
    ReadError,
    MinedReceiptMissing,
    Receipt { status: Option<&'a str> },
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReceiptStatus {
    Pending,
    Error,
    MinedMissing,
    Unknown,
    Success,
    Revert,
}

pub(super) fn classify_receipt(observation: ReceiptObservation<'_>) -> ReceiptStatus {
    match observation {
        ReceiptObservation::PendingTransaction => ReceiptStatus::Pending,
        ReceiptObservation::ReadError => ReceiptStatus::Error,
        ReceiptObservation::MinedReceiptMissing => ReceiptStatus::MinedMissing,
        ReceiptObservation::Receipt { status: Some("0x1") } => ReceiptStatus::Success,
        ReceiptObservation::Receipt { status: Some("0x0") } => ReceiptStatus::Revert,
        ReceiptObservation::Receipt { .. } | ReceiptObservation::Unknown => ReceiptStatus::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn wei_parses_decimal_and_hex_without_losing_precision() {
        assert_eq!(parse_wei("0"), Ok(U256::zero()));
        assert_eq!(parse_wei("0x0"), Ok(U256::zero()));
        assert_eq!(parse_wei("1000000000000000000"), parse_wei("0xde0b6b3a7640000"));
        let max = U256::MAX;
        assert_eq!(parse_wei(&max.to_string()), Ok(max));
        assert_eq!(parse_wei(&format!("{max:#x}")), Ok(max));
        assert!(parse_wei("115792089237316195423570985008687907853269984665640564039457584007913129639936").is_err());
        assert!(parse_wei(&format!("0x1{}", "0".repeat(64))).is_err());
    }

    #[test]
    fn invalid_or_absent_values_never_become_zero() {
        for raw in ["", "0x", "0xgg", "-1", "+1", " 1", "1.0", "0X1"] {
            assert!(parse_wei(raw).is_err(), "{raw:?}");
            assert_eq!(format_wei_value(&json!(raw)), None);
        }
        assert_eq!(format_wei_value(&Value::Null), None);
        assert_eq!(format_wei_value(&json!(0)), None);
        assert_eq!(format_wei_value(&json!("0x0")).as_deref(), Some("0"));
    }

    #[test]
    fn ether_format_is_exact_for_fractional_and_large_values() {
        for (raw, expected) in [
            ("0", "0"),
            ("1", "0.000000000000000001"),
            ("100000000000000000", "0.1"),
            ("1000000000000000000", "1"),
            ("1000000000000000001", "1.000000000000000001"),
            ("340282366920938463463374607431768211456", "340282366920938463463.374607431768211456"),
            ("115792089237316195423570985008687907853269984665640564039457584007913129639935", "115792089237316195423570985008687907853269984665640564039457.584007913129639935"),
        ] {
            assert_eq!(format_ether(parse_wei(raw).unwrap()), expected);
        }
    }

    #[test]
    fn receipt_classification_requires_explicit_observation() {
        for (observation, expected) in [
            (ReceiptObservation::PendingTransaction, ReceiptStatus::Pending),
            (ReceiptObservation::ReadError, ReceiptStatus::Error),
            (ReceiptObservation::MinedReceiptMissing, ReceiptStatus::MinedMissing),
            (ReceiptObservation::Unknown, ReceiptStatus::Unknown),
            (ReceiptObservation::Receipt { status: Some("0x1") }, ReceiptStatus::Success),
            (ReceiptObservation::Receipt { status: Some("0x0") }, ReceiptStatus::Revert),
            (ReceiptObservation::Receipt { status: None }, ReceiptStatus::Unknown),
            (ReceiptObservation::Receipt { status: Some("0x2") }, ReceiptStatus::Unknown),
            (ReceiptObservation::Receipt { status: Some("0x01") }, ReceiptStatus::Unknown),
            (ReceiptObservation::Receipt { status: Some("") }, ReceiptStatus::Unknown),
        ] {
            assert_eq!(classify_receipt(observation), expected);
        }
    }
}
