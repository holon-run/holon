use super::*;

#[test]
fn uses_actual_input_plus_signed_content_delta_without_relaxing_floor() {
    let previous = ProjectionInputEstimate {
        original_tokens: 7000,
        text_tokens: 6600,
    };
    let current = ProjectionInputEstimate {
        original_tokens: 7000 + 600 - 100,
        text_tokens: 7100,
    };
    assert_eq!(
        current
            .estimate(Some(TurnInputCalibration::new(previous, 8000)))
            .0,
        8500
    );
    assert_eq!(
        current
            .estimate(Some(TurnInputCalibration::new(previous, 6000)))
            .0,
        7500
    );
}

#[test]
fn rounds_up_the_text_margin_without_inflating_structure() {
    let input = ProjectionInputEstimate {
        original_tokens: 301,
        text_tokens: 101,
    };
    assert_eq!(input.estimate(None), (332, "unknown_tokenizer_text_margin"));
}
