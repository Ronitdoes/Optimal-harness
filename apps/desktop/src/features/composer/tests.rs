use super::{menus::*, render::*, *};

#[test]
fn slash_commands_match_standalone_and_inline_plan_tokens() {
    assert_eq!(SlashCommand::matching("/", 1).count(), 3);
    assert_eq!(
        SlashCommand::matching("/mo", 3).next(),
        Some(SlashCommand::Models)
    );
    assert_eq!(
        SlashCommand::matching("/plan ", 6).next(),
        Some(SlashCommand::Plan)
    );
    assert_eq!(
        SlashCommand::matching("please use /pl", 14).next(),
        Some(SlashCommand::Plan)
    );
    assert_eq!(
        SlashCommand::matching("design /plan then code", 12).next(),
        Some(SlashCommand::Plan)
    );
    for (prompt, cursor) in [
        ("/home/project", 13),
        ("/pl ", 4),
        ("please use /mo", 14),
        ("src/plan", 8),
    ] {
        assert!(
            SlashCommand::matching(prompt, cursor).next().is_none(),
            "{prompt}"
        );
    }
}

#[test]
fn older_usage_uses_the_request_models_context_limit() {
    let mut context = PromptContext {
        input_tokens: 323_600,
        window_tokens: None,
        estimated: false,
        model: Some("provider/large".into()),
        cache_hit_ratio: None,
    };
    let windows = BTreeMap::from([("provider/large".into(), 475_000)]);
    assert_eq!(
        context_limit(&context, "provider/other", Some(16_000), &windows),
        Some(475_000)
    );
    assert_eq!(
        context_limit(&context, "provider/large", Some(400_000), &windows),
        Some(400_000)
    );
    assert_eq!(
        context_limit(&context, "provider/other", None, &BTreeMap::new()),
        None
    );
    context.window_tokens = Some(512_000);
    assert_eq!(
        context_limit(&context, "provider/other", None, &windows),
        Some(512_000)
    );
}

mod reasoning_tests {
    use super::*;

    #[test]
    fn menu_offers_advertised_levels_and_uses_short_labels_in_compact_layouts() {
        let mut model = ReasoningCapabilities {
            mandatory: true,
            efforts: vec![ReasoningEffort::High],
            default_effort: Some(ReasoningEffort::High),
            default_enabled: Some(true),
        };
        let fixed = fixed_reasoning(&model).unwrap();
        assert_eq!(reasoning_trigger_text(fixed, false), "Reasoning · High");
        assert_eq!(reasoning_trigger_text(fixed, true), "High");
        model.efforts.push(ReasoningEffort::Low);
        assert_eq!(fixed_reasoning(&model), None);
        assert_eq!(
            reasoning_options(&model),
            [
                ReasoningSetting::Auto,
                ReasoningSetting::Effort(ReasoningEffort::High),
                ReasoningSetting::Effort(ReasoningEffort::Low)
            ]
        );
        model.mandatory = false;
        assert_eq!(
            reasoning_options(&model),
            [
                ReasoningSetting::Auto,
                ReasoningSetting::Off,
                ReasoningSetting::Effort(ReasoningEffort::High),
                ReasoningSetting::Effort(ReasoningEffort::Low)
            ]
        );
        model.efforts.clear();
        assert_eq!(
            reasoning_options(&model),
            [
                ReasoningSetting::Auto,
                ReasoningSetting::On,
                ReasoningSetting::Off
            ]
        );
    }
}
