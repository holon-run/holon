use super::*;
use serde_json::json;

#[test]
fn empty_text_estimates_to_zero() {
    assert_eq!(estimate_text_tokens(""), 0);
    let acc = TokenEstimateAccumulator::new();
    assert_eq!(acc.finish(), 0);
}

#[test]
fn ascii_alnum_and_whitespace_weight_is_quarter_token_per_char() {
    assert_eq!(estimate_text_tokens("abcd"), 1);
    assert_eq!(estimate_text_tokens("abcde"), 2);
    assert_eq!(estimate_text_tokens("hello world "), 3); // 12 * 15 = 180 / 60 = 3
    let english = "The quick brown fox jumps over the lazy dog "; // 44 chars -> 11 tokens
    assert_eq!(estimate_text_tokens(english), 11);
}

#[test]
fn ascii_punctuation_and_code_symbols_weight_is_one_third_token_per_char() {
    assert_eq!(estimate_text_tokens("{}:"), 1); // 3 * 20 = 60 / 60 = 1
    assert_eq!(estimate_text_tokens("{}::"), 2); // 4 * 20 = 80 -> ceil(80/60) = 2
    let code = "fn foo(a: &str) -> Result<()> { Ok(()) }";
    let plain_len_quarter = code.chars().count().div_ceil(4);
    assert!(
        estimate_text_tokens(code) > plain_len_quarter,
        "code punctuation must weigh more than plain alphanumeric text"
    );
}

#[test]
fn cjk_and_multibyte_weight_is_1_4_tokens_per_char_with_exact_fixed_point_ceiling() {
    // 5 CJK chars = 5 * 84 = 420 units = 7 tokens exactly.
    assert_eq!(estimate_text_tokens("你好世界啊"), 7);
    // 1 CJK char = 84 units -> ceil(84/60) = 2 tokens.
    assert_eq!(estimate_text_tokens("中"), 2);
    // 1000 CJK chars = 1400 tokens (eliminating 4-6x underestimate from chars/4 = 250).
    let long_cjk = "中文测试文本".repeat(167); // 1002 chars -> ceil(1002 * 84 / 60) = 1403
    assert_eq!(estimate_text_tokens(&long_cjk), 1403);
    assert_eq!(estimate_text_tokens("🚀🎉🔥✅🎯"), 7);
}

#[test]
fn mixed_chinese_and_english_text_is_deterministic_and_additive_in_units() {
    let text = "Holon 上下文预算规划器 (Phase 2 & 3): 支持中文与 Rust 代码!";
    let mut acc = TokenEstimateAccumulator::new();
    for ch in text.chars() {
        acc.push_char(ch);
    }
    assert_eq!(acc.finish(), estimate_text_tokens(text));
    assert_eq!(text_token_units(text), acc.units());
    // Must exceed naive chars/4 significantly because of CJK characters.
    let naive_chars_quarter = text.chars().count().div_ceil(4);
    assert!(estimate_text_tokens(text) > naive_chars_quarter * 2);
}

#[test]
fn json_value_estimator_matches_compact_serialized_text_without_allocation() {
    let value = json!({
        "tool": "ExecCommand",
        "exit_status": 101,
        "ok": false,
        "empty": null,
        "msg": "编译失败: \"missing field\"\nline 2\t\x01",
        "items": [1, -42, true, "中文"]
    });
    let serialized = serde_json::to_string(&value).unwrap();
    assert_eq!(
        estimate_json_tokens(&value),
        estimate_text_tokens(&serialized)
    );
}
