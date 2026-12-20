use super::*;

fn request(target_ref: &str) -> SolveRequest {
    SolveRequest {
        target_ref: target_ref.to_string(),
        repo: None,
        base: Some("main".into()),
        goal: None,
        role: None,
        agent_id: None,
        template: None,
        max_turns: Some(1),
        timeout_seconds: None,
        authority_class: AuthorityClass::OperatorInstruction,
        json: true,
        workspace_root: None,
        cwd: None,
        input_dir: None,
        output_dir: None,
    }
}

#[test]
fn parse_owner_repo_number_ref() {
    let target = parse_github_target("holon-run/holon#123", None)
        .unwrap()
        .unwrap();
    assert_eq!(target.repo, "holon-run/holon");
    assert_eq!(target.number, 123);
    assert_eq!(target.kind, GitHubTargetKind::IssueOrPullRequest);
}

#[test]
fn parse_github_pull_url() {
    let target = parse_github_target("https://github.com/holon-run/holon/pull/753", None)
        .unwrap()
        .unwrap();
    assert_eq!(target.repo, "holon-run/holon");
    assert_eq!(target.number, 753);
    assert_eq!(target.kind, GitHubTargetKind::PullRequest);
    assert_eq!(target.url, "https://github.com/holon-run/holon/pull/753");
}

#[test]
fn build_prompt_contains_github_skill_contract() {
    let request = request("holon-run/holon#123");
    let target = parse_github_target(&request.target_ref, None).unwrap();
    let prompt = build_solve_prompt(&request, target.as_ref(), Path::new("/tmp/out"));
    assert!(prompt.contains("github-issue-solve"));
    assert!(prompt.contains("github-pr-fix"));
    assert!(prompt.contains("github-review"));
    assert!(prompt.contains("/tmp/out/manifest.json"));
}

#[test]
fn build_prompt_adds_review_publish_guardrails_for_review_goals() {
    let mut request = request("https://github.com/holon-run/holon-test/issues/52");
    request.goal = Some(
        "Review the target pull request only. Publish one concise review or PR comment.".into(),
    );
    let target = parse_github_target(&request.target_ref, None).unwrap();
    let prompt = build_solve_prompt(&request, target.as_ref(), Path::new("/tmp/out"));

    assert!(prompt.contains("Review publishing guardrails"));
    assert!(prompt.contains("single-shot external side effect"));
    assert!(prompt.contains("one PR review or one PR comment, not both"));
    assert!(prompt.contains("After any review/comment publish command succeeds"));
    assert!(prompt.contains("verify existing reviews/comments for the same head SHA"));
}

#[test]
fn review_publish_guardrails_do_not_match_preview_text() {
    let mut request = request("https://github.com/holon-run/holon-test/issues/52");
    request.goal = Some("Generate a preview artifact for the target issue.".into());
    let target = parse_github_target(&request.target_ref, None).unwrap();
    let prompt = build_solve_prompt(&request, target.as_ref(), Path::new("/tmp/out"));

    assert!(!prompt.contains("Review publishing guardrails"));
}

#[test]
fn agent_template_retry_only_matches_specific_create_agent_error() {
    let expected = anyhow!(
            "agent github-solve already exists; template initialization only applies when creating a new agent"
        );
    assert!(is_agent_template_already_initialized_error(&expected));

    let unrelated = anyhow!("target file already exists: README.md");
    assert!(!is_agent_template_already_initialized_error(&unrelated));
}
