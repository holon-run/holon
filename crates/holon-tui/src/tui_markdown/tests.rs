use super::{render_markdown_text, render_markdown_text_spaced};

fn flatten_lines(input: &str) -> Vec<String> {
    render_markdown_text(input)
        .lines
        .into_iter()
        .map(|line| line.spans.into_iter().map(|span| span.content).collect())
        .collect()
}

fn flatten_spaced_lines(input: &str) -> Vec<String> {
    render_markdown_text_spaced(input)
        .lines
        .into_iter()
        .map(|line| line.spans.into_iter().map(|span| span.content).collect())
        .collect()
}

#[test]
fn render_markdown_text_cases() {
    let flatten_cases = [
        (
            "inline_styles_and_links",
            "**Bold** and `code` with [docs](https://example.com)",
            vec!["Bold and code with docs (https://example.com)"],
        ),
        (
            "blockquote_and_lists",
            "> quoted\n>\n- one\n- two",
            vec!["> quoted", "- one", "- two"],
        ),
        (
            "fenced_code_block",
            "```rust\nfn main() {}\n```",
            vec!["```rust", "    fn main() {}", "```"],
        ),
        (
            "fenced_code_block_without_language",
            "```\nplain\n```",
            vec!["```", "    plain", "```"],
        ),
        (
            "indented_code_block",
            "    one\n    two",
            vec!["    one", "    two"],
        ),
    ];
    for (case, input, expected) in flatten_cases {
        assert_eq!(flatten_lines(input), expected, "case={case}");
    }
}

#[test]
fn render_markdown_text_spaced_cases() {
    let spaced_cases = [
        (
            "blank_line_between_top_level_blocks",
            "First\n\nSecond\n\n- one\n- two",
            vec!["First", "", "Second", "", "- one", "- two"],
        ),
        (
            "blank_line_between_heading_and_body",
            "### Title\n\nBody",
            vec!["### Title", "", "Body"],
        ),
    ];
    for (case, input, expected) in spaced_cases {
        assert_eq!(flatten_spaced_lines(input), expected, "case={case}");
    }
}
