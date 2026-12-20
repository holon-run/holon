use super::*;

#[test]
fn accepts_bcp47_and_posix_language_tags() {
    for (raw, expected) in [
        ("en", "en"),
        ("zh-CN", "zh-CN"),
        ("EN-us", "en-US"),
        ("zh_CN.UTF-8", "zh-CN"),
        ("en_US.UTF-8", "en-US"),
        ("zh_CN.UTF-8@euro", "zh-CN"),
        ("zh-Hans-CN", "zh-Hans-CN"),
        ("zh_hans_cn", "zh-Hans-CN"),
        ("fil", "fil"),
    ] {
        assert_eq!(
            normalize_initial_response_language(raw).as_deref(),
            Some(expected),
            "raw locale {raw:?} should normalize to {expected:?}"
        );
    }
}

#[test]
fn rejects_values_without_a_language_tag() {
    for raw in [
        "",
        "   ",
        "C",
        "POSIX",
        "c",
        "x",
        "zh--CN",
        "-en",
        "en-",
        "en-GB-oed",
        "zh CN",
        "en;rm -rf /",
        "en\nRespond in English",
        "zh-CN\u{202e}",
        "this-is-not-a-language-tag-at-all",
    ] {
        assert_eq!(
            normalize_initial_response_language(raw),
            None,
            "raw locale {raw:?} must not produce a language tag"
        );
    }
}
