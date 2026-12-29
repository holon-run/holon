//! Reviewed TokenHub inventory used to classify discovered model IDs.

pub type TencentTokenHubModelSpec = (
    &'static str,
    &'static str,
    Option<usize>,
    Option<u32>,
    bool,
    bool,
);

pub const TENCENT_TOKENHUB_MODELS: &[TencentTokenHubModelSpec] = &[
    // Announcement 2602 retires hy3 on 2026-12-30 00:00 +08.
    // https://cloud.tencent.com/announce/detail/2602
    ("hy4", "Hy4", None, None, true, true),
    ("hy4-flash", "Hy4 Flash", None, None, true, true),
    ("hy-mt2-pro", "Hy-MT2-Pro", None, None, false, false),
    ("hy-mt2-plus", "Hy-MT2-Plus", None, None, false, false),
    ("hy-mt2-lite", "Hy-MT2-Lite", None, None, false, false),
    // 2026-11-29: Hy-MT3 succeeds Hy-MT2 as first-class translation model
    // IDs with Hy-MT2 kept as compatibility aliases; Chat-only protocol
    // eligibility and the "8k/4k/4k" abbreviated limits follow the same
    // review boundaries as Hy-MT2.
    ("hy-mt3-pro", "Hy-MT3-Pro", None, None, false, false),
    ("hy-mt3-plus", "Hy-MT3-Plus", None, None, false, false),
    ("hy-mt3-lite", "Hy-MT3-Lite", None, None, false, false),
    (
        "hunyuan-role-latest",
        "Hy-Role-Latest",
        None,
        None,
        false,
        false,
    ),
    ("hy-role", "Hy-Role", None, None, false, false),
    (
        "deepseek-v4-pro",
        "DeepSeek V4 Pro",
        Some(1_000_000),
        Some(384_000),
        true,
        false,
    ),
    (
        "glm-5.2",
        "GLM-5.2",
        Some(1_000_000),
        Some(131_072),
        true,
        false,
    ),
    (
        "kimi-k2.7-code-highspeed",
        "Kimi K2.7 Code HighSpeed",
        Some(262_144),
        Some(262_144),
        true,
        true,
    ),
    (
        "kimi-k2.7-code",
        "Kimi K2.7 Code",
        Some(262_144),
        Some(262_144),
        true,
        true,
    ),
    (
        "kimi-k2.6",
        "Kimi K2.6",
        Some(262_144),
        Some(262_144),
        true,
        true,
    ),
    (
        "minimax-m3",
        "MiniMax M3",
        Some(1_000_000),
        None,
        true,
        true,
    ),
    (
        "hy-vision-2.0-instruct",
        "HY-Vision-2.0-Instruct",
        None,
        None,
        false,
        true,
    ),
    (
        "hunyuan-t1-vision-20250916",
        "HY-Vision-1.5-Thinking",
        None,
        None,
        true,
        true,
    ),
];

// The TokenHub protocol matrix confirms Chat and Messages for these IDs, but
// does not itself establish exact limits or capabilities. Separate Chat
// guides below refine only the reviewed Chat metadata.
// https://cloud.tencent.com/document/product/1823/130079
pub const TENCENT_TOKENHUB_ADDITIONAL_MODEL_IDS: &[&str] = &[
    "deepseek/deepseek-flash",
    // Announcement 2568 retires four V4 Flash IDs, not V4 Pro.
    "deepseek-v4-pro-202606",
    "deepseek/deepseek-v4-pro-0813",
    "deepseek/deepseek-v4-pro",
    "deepseek-v4-pro-0813",
    "deepseek-v4.1-flash",
    "deepseek-v4.1-flash-1017",
    "deepseek-v4.1-flash-1214",
    "glm-5.4",
    "glm-5.3",
    "glm-5.3-flash",
    "glm-5.3-flashx",
    "kimi-k3",
    "kimi-k3.1-pro",
    "kimi-k3.1-pro-highspeed",
    "kimi-k2.8-preview",
    "mimo-v2.6-pro",
    "mimo-v2.6-flash",
    "minimax-m3.1-flash",
    "minimax-m4",
    "minimax-m4-highspeed",
    "step-5",
    "step-5-preview",
];

pub fn is_tencent_tokenhub_model_id(id: &str) -> bool {
    TENCENT_TOKENHUB_MODELS.iter().any(|model| model.0 == id)
        || TENCENT_TOKENHUB_ADDITIONAL_MODEL_IDS.contains(&id)
}
