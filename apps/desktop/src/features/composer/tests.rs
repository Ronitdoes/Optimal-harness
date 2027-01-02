use super::{menus::*, render::*, *};

#[test]
fn slash_commands_match_standalone_and_inline_plan_tokens() {
    assert_eq!(SlashCommand::matching("/", 1).count(), 7);
    for command in ["/skills", "/mcp", "/compact"] {
        assert_eq!(SlashCommand::matching(command, command.len()).count(), 1);
        let inline = format!("explain {command}");
        assert_eq!(SlashCommand::matching(&inline, inline.len()).count(), 0);
    }
    assert_eq!(
        SlashCommand::matching("/br", 3).next(),
        Some(SlashCommand::Browser)
    );
    assert_eq!(SlashCommand::matching("see /br", 7).next(), None);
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
fn browser_start_is_explicit_and_never_overrides_planning() {
    use optimal_runtime::protocol::desktop::{AttachedPrompt, Start};
    let task = |text: &str, plan| {
        Desktop::start_prompt(
            AttachedPrompt {
                text: text.into(),
                attachments: Vec::new(),
            },
            plan,
        )
    };
    assert!(matches!(
        task("/browser test a page", false),
        Start::Browser { .. }
    ));
    assert!(matches!(
        task("/browser test a page", true),
        Start::Plan { .. }
    ));
    assert!(matches!(
        task("Explain /browser", false),
        Start::Prompt { .. }
    ));
    assert!(matches!(task("/browser/path", false), Start::Prompt { .. }));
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

    #[test]
    fn footer_effort_segments_vary_by_catalog_capability_and_sort_ascending() {
        use super::super::model_popover::{
            active_effort_label, footer_reasoning_options, model_trigger_parts,
        };
        let aion = ReasoningCapabilities {
            mandatory: false,
            efforts: vec![
                ReasoningEffort::Max,
                ReasoningEffort::High,
                ReasoningEffort::Low,
            ],
            default_effort: None,
            default_enabled: None,
        };
        assert_eq!(
            footer_reasoning_options(&aion),
            [
                ReasoningSetting::Effort(ReasoningEffort::Low),
                ReasoningSetting::Effort(ReasoningEffort::High),
                ReasoningSetting::Effort(ReasoningEffort::Max),
            ]
        );
        let single_optional = ReasoningCapabilities {
            mandatory: false,
            efforts: vec![ReasoningEffort::High],
            default_effort: None,
            default_enabled: None,
        };
        assert_eq!(
            footer_reasoning_options(&single_optional),
            [
                ReasoningSetting::Off,
                ReasoningSetting::Effort(ReasoningEffort::High),
            ]
        );
        let toggle_only = ReasoningCapabilities {
            mandatory: false,
            efforts: vec![],
            default_effort: None,
            default_enabled: None,
        };
        assert_eq!(
            footer_reasoning_options(&toggle_only),
            [ReasoningSetting::Off, ReasoningSetting::On]
        );
        let mandatory_on = ReasoningCapabilities {
            mandatory: true,
            efforts: vec![],
            default_effort: None,
            default_enabled: Some(true),
        };
        assert_eq!(
            footer_reasoning_options(&mandatory_on),
            [ReasoningSetting::On]
        );
        assert_eq!(
            active_effort_label(Some(&aion), ReasoningSetting::Effort(ReasoningEffort::Low)),
            Some("Low")
        );
        assert_eq!(
            active_effort_label(Some(&aion), ReasoningSetting::Auto),
            None
        );
        assert_eq!(
            model_trigger_parts("DeepSeek V4.1 Flash 1214 Free", Some("Low")),
            ("DeepSeek V4.1 Flash 1214 Free".to_owned(), Some("Low"))
        );
        assert_eq!(
            model_trigger_parts("", Some("Low")),
            ("Select model".to_owned(), None)
        );
    }

    #[test]
    fn recent_models_deduplicate_cap_clean_names_and_persist() {
        use crate::app::model_picker::recent::{
            MAX_RECENT_MODELS, RecentModel, clean_display_name, load_recent, record_recent,
            refresh_recent_metadata, save_recent, update_recent_reasoning,
        };
        assert_eq!(
            clean_display_name(
                "deepseek/deepseek-v4.1-flash-1214:free",
                Some("DeepSeek: DeepSeek V4.1 Flash 1214 (free)"),
                true,
            ),
            "DeepSeek V4.1 Flash 1214"
        );
        assert_eq!(
            clean_display_name(
                "anthropic/claude-fable-5.2",
                Some("Claude Fable 5.2"),
                false
            ),
            "Claude Fable 5.2"
        );
        let mut items = Vec::new();
        for i in 0..7 {
            record_recent(
                &mut items,
                RecentModel {
                    provider: "openrouter".into(),
                    model: format!("m/{i}"),
                    display_name: format!("Model {i}"),
                    reasoning: ReasoningSetting::Auto,
                    free: i % 2 == 0,
                },
            );
        }
        assert_eq!(items.len(), MAX_RECENT_MODELS);
        assert_eq!(items[0].model, "m/6");
        record_recent(
            &mut items,
            RecentModel {
                provider: "openrouter".into(),
                model: "m/3".into(),
                display_name: "Model 3".into(),
                reasoning: ReasoningSetting::Effort(ReasoningEffort::Max),
                free: false,
            },
        );
        assert_eq!(items.len(), MAX_RECENT_MODELS);
        assert_eq!(items[0].model, "m/3");
        assert!(update_recent_reasoning(
            &mut items,
            "openrouter",
            "m/3",
            ReasoningSetting::Effort(ReasoningEffort::Low),
        ));
        assert_eq!(
            items[0].reasoning,
            ReasoningSetting::Effort(ReasoningEffort::Low)
        );
        let meta = BTreeMap::from([(
            "m/3".into(),
            optimal_providers::ModelDisplayInfo {
                name: "Vendor: Renamed Model (free)".into(),
                free: true,
            },
        )]);
        assert!(refresh_recent_metadata(&mut items, "openrouter", &meta));
        assert_eq!(items[0].display_name, "Renamed Model");
        assert!(items[0].free);

        let dir = tempfile::tempdir().unwrap();
        save_recent(dir.path(), &items);
        assert_eq!(load_recent(dir.path()), items);
    }
}
