// Created by worker on 2026-12-05

use ace_core::{AceError, AceResult, Value};
use std::cmp::Ordering;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum KeyPart {
    Integer(i128),
    Number(Decimal),
    Bytes(Vec<u8>),
}

impl Ord for KeyPart {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Integer(a), Self::Integer(b)) => a.cmp(b),
            (Self::Number(a), Self::Number(b)) => a.cmp(b),
            (Self::Bytes(a), Self::Bytes(b)) => a.cmp(b),
            (Self::Integer(_), _) | (Self::Number(_), Self::Bytes(_)) => Ordering::Less,
            (_, Self::Integer(_)) | (Self::Bytes(_), Self::Number(_)) => Ordering::Greater,
        }
    }
}

impl PartialOrd for KeyPart {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Decimal {
    negative: bool,
    exponent: i32,
    digits: String,
}

impl Decimal {
    pub(super) fn read(value: &Value) -> AceResult<Self> {
        match value {
            Value::I64(value) => Self::parse(&value.to_string()),
            Value::U64(value) => Self::parse(&value.to_string()),
            Value::String(value) => Self::parse(value),
            _ => Err(AceError::msg("Expected an exact numeric value")),
        }
    }

    fn parse(text: &str) -> AceResult<Self> {
        let invalid = || AceError::msg("Invalid exact numeric value");
        let text = text.trim();
        let negative = text.starts_with('-');
        let text = text.strip_prefix(['+', '-']).unwrap_or(text);
        let (mantissa, scale) = match text.split_once(['e', 'E']) {
            Some((base, exponent)) => (base, exponent.parse::<i32>().map_err(|_| invalid())?),
            None => (text, 0),
        };
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let mut digits = [whole, fraction].concat();
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid());
        }
        let leading = digits.bytes().take_while(|digit| *digit == b'0').count();
        if leading == digits.len() {
            return Ok(Self {
                negative: false,
                exponent: i32::MIN,
                digits: String::new(),
            });
        }
        let exponent = i32::try_from(whole.len())
            .ok()
            .and_then(|whole| whole.checked_add(scale))
            .and_then(|exponent| exponent.checked_sub(i32::try_from(leading).ok()?))
            .ok_or_else(invalid)?;
        digits.drain(..leading);
        digits.truncate(digits.trim_end_matches('0').len());
        Ok(Self {
            negative,
            exponent,
            digits,
        })
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        match self.negative.cmp(&other.negative) {
            Ordering::Less => Ordering::Greater,
            Ordering::Greater => Ordering::Less,
            Ordering::Equal => {
                let magnitude = self
                    .exponent
                    .cmp(&other.exponent)
                    .then_with(|| self.digits.cmp(&other.digits));
                if self.negative {
                    magnitude.reverse()
                } else {
                    magnitude
                }
            }
        }
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub(super) fn decode_hex(value: &Value) -> AceResult<Vec<u8>> {
    let value = value
        .as_str()
        .ok_or_else(|| AceError::msg("Expected a hexadecimal value"))?;
    let (pairs, remainder) = value.as_bytes().as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(AceError::msg("Invalid hexadecimal value"));
    }
    pairs
        .iter()
        .map(|pair| {
            let upper = char::from(pair[0]).to_digit(16);
            let lower = char::from(pair[1]).to_digit(16);
            match (upper, lower) {
                (Some(upper), Some(lower)) => Ok((upper * 16 + lower) as u8),
                _ => Err(AceError::msg("Invalid hexadecimal value")),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_decimal_keys_without_floating_point_rounding() {
        let numbers = [
            "-9223372036854775808",
            "-0.01",
            "0.00",
            "0.000000000001",
            "1.01",
            "1.012",
            "10000000000000000000000000000000000001",
            "10000000000000000000000000000000000002",
        ];
        let numbers = numbers.map(|value| Decimal::read(&Value::from(value)).unwrap());
        assert!(numbers.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(
            Decimal::read(&Value::from("000.012300")).unwrap(),
            Decimal::read(&Value::from("1.23e-2")).unwrap()
        );
    }
}
