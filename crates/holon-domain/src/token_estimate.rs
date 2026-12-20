//! Unified zero-vocabulary, deterministic character-category weighted token estimator.
//!
//! Uses fixed-point integer arithmetic (denominator = 60) with ceiling rounding so
//! estimates are fast, heap-free, deterministic across platforms, and avoid the 4-6x
//! underestimate that naive `chars / 4` produces for CJK/multibyte text:
//! - ASCII alphanumeric & whitespace: `0.25 tok/char` (`15/60`, 4 chars = 1 token)
//! - ASCII punctuation / code & JSON symbols: `1/3 tok/char` (`20/60`, 3 chars = 1 token)
//! - CJK ideographs, fullwidth symbols, emoji, and other multibyte chars: `1.4 tok/char`
//!   (`84/60`, 5 chars = 7 tokens)

use serde_json::Value;

/// Common fixed-point denominator (`lcm(4, 3, 5) = 60`).
pub const TOKEN_UNIT_DENOM: u64 = 60;
/// `0.25 tok/char` (`15 / 60`).
pub const ASCII_ALNUM_OR_SPACE_UNITS: u64 = 15;
/// `1/3 tok/char` (`20 / 60`, ~`0.33 tok/char`).
pub const ASCII_PUNCT_OR_SYMBOL_UNITS: u64 = 20;
/// `1.4 tok/char` (`84 / 60`, 5 chars = 7 tokens).
pub const MULTIBYTE_CHAR_UNITS: u64 = 84;

/// Fixed-point token units for a single Unicode scalar value.
#[inline]
pub const fn char_token_units(ch: char) -> u64 {
    if ch.is_ascii() {
        if ch.is_ascii_alphanumeric() || ch.is_ascii_whitespace() {
            ASCII_ALNUM_OR_SPACE_UNITS
        } else {
            ASCII_PUNCT_OR_SYMBOL_UNITS
        }
    } else {
        MULTIBYTE_CHAR_UNITS
    }
}

/// Convert accumulated fixed-point token units to an integer token count (ceiling).
/// Returns `0` for `0` units.
#[inline]
pub const fn units_to_tokens(units: u64) -> usize {
    if units == 0 {
        return 0;
    }
    let tokens = units.div_ceil(TOKEN_UNIT_DENOM);
    if tokens > usize::MAX as u64 {
        usize::MAX
    } else {
        tokens as usize
    }
}

/// Maximum fixed-point token units that still round up to `<= tokens`.
#[inline]
pub const fn tokens_to_max_units(tokens: usize) -> u64 {
    (tokens as u64).saturating_mul(TOKEN_UNIT_DENOM)
}

/// Accumulate fixed-point token units for `text` in a single linear pass with zero allocations.
#[inline]
pub fn text_token_units(text: &str) -> u64 {
    let mut units = 0u64;
    for ch in text.chars() {
        units = units.saturating_add(char_token_units(ch));
    }
    units
}

/// Estimate token count for plain text. Empty text returns `0`.
#[inline]
pub fn estimate_text_tokens(text: &str) -> usize {
    units_to_tokens(text_token_units(text))
}

/// Fixed-point token units for a JSON-escaped string literal (including surrounding quotes),
/// without allocating the escaped string.
#[inline]
pub fn json_string_token_units(text: &str) -> u64 {
    // Opening and closing double quotes.
    let mut units = ASCII_PUNCT_OR_SYMBOL_UNITS.saturating_mul(2);
    for ch in text.chars() {
        let delta = match ch {
            '"' | '\\' => ASCII_PUNCT_OR_SYMBOL_UNITS.saturating_mul(2),
            '\x08' | '\x0c' | '\n' | '\r' | '\t' => {
                // `\b`, `\f`, `\n`, `\r`, `\t`: backslash + ASCII letter.
                ASCII_PUNCT_OR_SYMBOL_UNITS + ASCII_ALNUM_OR_SPACE_UNITS
            }
            c if (c as u32) <= 0x1f => {
                // `\u00XX`: backslash + `u` + 4 hex digits.
                ASCII_PUNCT_OR_SYMBOL_UNITS + ASCII_ALNUM_OR_SPACE_UNITS.saturating_mul(5)
            }
            _ => char_token_units(ch),
        };
        units = units.saturating_add(delta);
    }
    units
}

/// Accumulate fixed-point token units for a `serde_json::Value` as compact JSON,
/// without allocating a serialized JSON string.
pub fn json_value_token_units(value: &Value) -> u64 {
    match value {
        Value::Null => ASCII_ALNUM_OR_SPACE_UNITS.saturating_mul(4),
        Value::Bool(true) => ASCII_ALNUM_OR_SPACE_UNITS.saturating_mul(4),
        Value::Bool(false) => ASCII_ALNUM_OR_SPACE_UNITS.saturating_mul(5),
        Value::Number(number) => {
            if let Some(n) = number.as_u64() {
                u64_decimal_token_units(n)
            } else if let Some(n) = number.as_i64() {
                let sign = if n < 0 {
                    ASCII_PUNCT_OR_SYMBOL_UNITS
                } else {
                    0
                };
                sign.saturating_add(u64_decimal_token_units(n.unsigned_abs()))
            } else {
                struct TokenUnitWriter(u64);
                impl std::fmt::Write for TokenUnitWriter {
                    fn write_str(&mut self, s: &str) -> std::fmt::Result {
                        self.0 = self.0.saturating_add(text_token_units(s));
                        Ok(())
                    }
                }
                let mut writer = TokenUnitWriter(0);
                let _ = std::fmt::write(&mut writer, format_args!("{number}"));
                writer.0
            }
        }
        Value::String(text) => json_string_token_units(text),
        Value::Array(values) => {
            let syntax = 2usize.saturating_add(values.len().saturating_sub(1)) as u64;
            let mut units = syntax.saturating_mul(ASCII_PUNCT_OR_SYMBOL_UNITS);
            for item in values {
                units = units.saturating_add(json_value_token_units(item));
            }
            units
        }
        Value::Object(map) => {
            let mut units = ASCII_PUNCT_OR_SYMBOL_UNITS.saturating_mul(2);
            for (index, (key, val)) in map.iter().enumerate() {
                if index > 0 {
                    units = units.saturating_add(ASCII_PUNCT_OR_SYMBOL_UNITS);
                }
                units = units
                    .saturating_add(json_string_token_units(key))
                    .saturating_add(ASCII_PUNCT_OR_SYMBOL_UNITS)
                    .saturating_add(json_value_token_units(val));
            }
            units
        }
    }
}

#[inline]
fn u64_decimal_token_units(mut n: u64) -> u64 {
    let mut digits = 1u64;
    while n >= 10 {
        n /= 10;
        digits += 1;
    }
    digits.saturating_mul(ASCII_ALNUM_OR_SPACE_UNITS)
}

/// Estimate token count for a `serde_json::Value` as compact JSON without heap allocation.
#[inline]
pub fn estimate_json_tokens(value: &Value) -> usize {
    units_to_tokens(json_value_token_units(value))
}

/// Zero-allocation streaming accumulator for fixed-point token estimation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenEstimateAccumulator {
    units: u64,
}

impl TokenEstimateAccumulator {
    #[inline]
    pub const fn new() -> Self {
        Self { units: 0 }
    }

    #[inline]
    pub fn push_char(&mut self, ch: char) {
        self.units = self.units.saturating_add(char_token_units(ch));
    }

    #[inline]
    pub fn push_str(&mut self, text: &str) {
        self.units = self.units.saturating_add(text_token_units(text));
    }

    #[inline]
    pub fn push_units(&mut self, units: u64) {
        self.units = self.units.saturating_add(units);
    }

    #[inline]
    pub const fn units(&self) -> u64 {
        self.units
    }

    #[inline]
    pub const fn finish(&self) -> usize {
        units_to_tokens(self.units)
    }
}

#[cfg(test)]
mod tests;
