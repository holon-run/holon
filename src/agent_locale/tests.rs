use super::*;

#[test]
fn locale_all_overrides_the_other_variables() {
    assert_eq!(
        detect_response_language_from(&[
            ("LC_ALL", "zh_CN.UTF-8"),
            ("LC_MESSAGES", "en_US.UTF-8"),
            ("LANG", "fr_FR.UTF-8"),
        ]),
        Some("zh-CN".to_string())
    );
}

#[test]
fn falls_back_to_locale_messages_then_lang() {
    assert_eq!(
        detect_response_language_from(&[("LC_MESSAGES", "en_US.UTF-8"), ("LANG", "fr_FR.UTF-8"),]),
        Some("en-US".to_string())
    );
    assert_eq!(
        detect_response_language_from(&[("LANG", "en_US.UTF-8")]),
        Some("en-US".to_string())
    );
}

#[test]
fn omits_the_hint_when_the_locale_cannot_be_mapped() {
    assert_eq!(
        detect_response_language_from(&[("LC_ALL", "C"), ("LANG", "zh_CN.UTF-8")]),
        None
    );
    assert_eq!(detect_response_language_from::<&str>(&[]), None);
}

#[test]
fn ignores_empty_locale_variables() {
    assert_eq!(
        detect_response_language_from(&[
            ("LC_ALL", ""),
            ("LC_MESSAGES", "  "),
            ("LANG", "zh_CN.UTF-8"),
        ]),
        Some("zh-CN".to_string())
    );
}
