use super::*;
use crate::tui::composer::ComposerState;
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum OverlayState {
    None,
    Agents {
        selected: usize,
    },
    Events {
        selected_event_id: Option<String>,
        detail_scroll: u16,
    },
    Transcript {
        scroll: u16,
    },
    AgentState {
        scroll: u16,
    },
    Tasks {
        selected: usize,
        detail_scroll: u16,
    },
    TurnDetails {
        selected_id: Option<String>,
        detail_scroll: u16,
    },
    SkillCatalog {
        catalog: Vec<SkillCatalogEntry>,
        selected: usize,
        detail_scroll: u16,
    },
    TemplateCatalog {
        catalog: Vec<AgentTemplateCatalogEntry>,
        selected: usize,
        detail_scroll: u16,
        mode: TemplateCatalogMode,
        pending_agent_id: Option<String>,
    },
    TemplateUrlInput {
        composer: ComposerState,
        mode: TemplateUrlInputMode,
        pending_agent_id: Option<String>,
    },
    ModelPicker {
        provider: Option<String>,
        filter: String,
        selected: usize,
    },
    ModelEffortPicker {
        model: String,
        options: Vec<String>,
        selected: usize,
        return_filter: String,
        return_selected: usize,
    },
    DebugPromptInput {
        composer: ComposerState,
    },
    DebugPromptView {
        title: String,
        dump: String,
        scroll: u16,
    },
    HelpView {
        scroll: u16,
    },
    DeleteConfirm {
        agent_id: String,
        cascade_supervised_children: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TemplateCatalogMode {
    Manage,
    SelectForAgentCreate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TemplateUrlInputMode {
    CreateAgent,
    Install,
}

pub(super) fn draw_overlay(frame: &mut Frame<'_>, app: &TuiApp) {
    match &app.overlay {
        OverlayState::None => {}
        OverlayState::Agents { selected } => draw_agents_overlay(frame, app, *selected),
        OverlayState::Events {
            selected_event_id,
            detail_scroll,
        } => draw_events_overlay(frame, app, selected_event_id.as_deref(), *detail_scroll),
        OverlayState::Transcript { scroll } => draw_transcript_overlay(frame, app, *scroll),
        OverlayState::AgentState { scroll } => draw_agent_state_overlay(frame, app, *scroll),
        OverlayState::Tasks {
            selected,
            detail_scroll,
        } => draw_tasks_overlay(frame, app, *selected, *detail_scroll),
        OverlayState::TurnDetails {
            selected_id,
            detail_scroll,
        } => draw_turn_details_overlay(frame, app, selected_id.as_deref(), *detail_scroll),
        OverlayState::SkillCatalog {
            catalog,
            selected,
            detail_scroll,
        } => draw_skill_catalog_overlay(frame, catalog, *selected, *detail_scroll),
        OverlayState::TemplateCatalog {
            catalog,
            selected,
            detail_scroll,
            mode,
            pending_agent_id,
        } => draw_template_catalog_overlay(
            frame,
            catalog,
            *selected,
            *detail_scroll,
            *mode,
            pending_agent_id.as_deref(),
        ),
        OverlayState::TemplateUrlInput {
            composer,
            mode,
            pending_agent_id,
        } => {
            let help = match mode {
                TemplateUrlInputMode::CreateAgent => pending_agent_id
                    .as_deref()
                    .map(|agent_id| {
                        format!("Enter a GitHub template URL to create agent `{agent_id}` with.")
                    })
                    .unwrap_or_else(|| "Enter a GitHub template URL.".into()),
                TemplateUrlInputMode::Install => {
                    "Enter a GitHub template URL to install into the user_global library.".into()
                }
            };
            draw_input_modal(
                frame,
                match mode {
                    TemplateUrlInputMode::CreateAgent => "Template URL",
                    TemplateUrlInputMode::Install => "Install Template",
                },
                &help,
                composer,
                82,
                7,
            )
        }
        OverlayState::ModelPicker {
            provider,
            filter,
            selected,
        } => draw_model_picker_overlay(frame, app, provider.as_deref(), filter, *selected),
        OverlayState::ModelEffortPicker {
            model,
            options,
            selected,
            ..
        } => draw_model_effort_picker_overlay(frame, app, model, options, *selected),
        OverlayState::DebugPromptInput { composer } => draw_input_modal(
            frame,
            "Debug Prompt",
            "Generate the effective prompt for the selected agent.",
            composer,
            76,
            7,
        ),
        OverlayState::DebugPromptView {
            title,
            dump,
            scroll,
        } => draw_large_text_overlay(frame, title, dump, *scroll),
        OverlayState::HelpView { scroll } => draw_help_overlay(frame, *scroll),
        OverlayState::DeleteConfirm {
            agent_id,
            cascade_supervised_children,
        } => draw_delete_confirm_overlay(frame, app, agent_id, *cascade_supervised_children),
    }
}

fn draw_agents_overlay(frame: &mut Frame<'_>, app: &TuiApp, selected: usize) {
    let popup = centered_rect(92, 80, frame.area());
    let layout = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(34), Constraint::Min(0)])
        .split(popup);
    frame.render_widget(Clear, popup);

    let items = if app.agents.is_empty() {
        vec![ListItem::new("No public agents")]
    } else {
        app.agents
            .iter()
            .map(|agent| {
                let marker = if agent.identity.is_default_agent {
                    "*"
                } else {
                    " "
                };
                let deleting_tag = match agent.identity.status {
                    crate::types::AgentRegistryStatus::Deleting => " [deleting]",
                    _ => "",
                };
                let label = format!(
                    "{} {} [{}]{}",
                    marker,
                    agent.identity.agent_id,
                    render::trim(&format!("{:?}", agent.agent.status), 12),
                    deleting_tag
                );
                ListItem::new(label)
            })
            .collect::<Vec<_>>()
    };
    let list = List::new(items)
        .block(Block::default().title("Agents").borders(Borders::ALL))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("> ");
    let mut state = ListState::default();
    let selected = (!app.agents.is_empty()).then(|| selected.min(app.agents.len() - 1));
    state.select(selected);
    frame.render_stateful_widget(list, layout[0], &mut state);

    let text = app
        .agents
        .get(selected.unwrap_or(0))
        .map(render::render_summary)
        .unwrap_or_else(|| "No agent selected.".to_string());
    let detail = Paragraph::new(text)
        .block(Block::default().title("Agent Detail").borders(Borders::ALL))
        .wrap(Wrap { trim: false });
    frame.render_widget(detail, layout[1]);
}

fn draw_events_overlay(
    frame: &mut Frame<'_>,
    app: &TuiApp,
    selected_event_id: Option<&str>,
    detail_scroll: u16,
) {
    let popup = centered_rect(94, 82, frame.area());
    let layout = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(44), Constraint::Min(0)])
        .split(popup);
    frame.render_widget(Clear, popup);

    let events = app
        .projection
        .as_ref()
        .map(|projection| projection.event_log())
        .unwrap_or(&[]);

    let items = if events.is_empty() {
        vec![ListItem::new("No raw events observed yet")]
    } else {
        events
            .iter()
            .rev()
            .map(render::render_projection_event_summary)
            .map(ListItem::new)
            .collect::<Vec<_>>()
    };
    let mut state = ListState::default();
    if !events.is_empty() {
        state.select(Some(
            selected_event_id
                .and_then(|event_id| event_reverse_index(events, event_id))
                .unwrap_or(0)
                .min(events.len().saturating_sub(1)),
        ));
    }
    let list = List::new(items)
        .block(Block::default().title("Raw Events").borders(Borders::ALL))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("> ");
    frame.render_stateful_widget(list, layout[0], &mut state);

    let detail_text = events
        .iter()
        .rev()
        .nth(
            selected_event_id
                .and_then(|event_id| event_reverse_index(events, event_id))
                .unwrap_or(0),
        )
        .map(|event| {
            let payload = serde_json::to_string_pretty(&event.payload).unwrap_or_else(|_| {
                serde_json::to_string(&event.payload).unwrap_or_else(|_| "<invalid json>".into())
            });
            format!(
                "Id: {}\nSeq: {}\nTime: {}\nLane: {:?}\nType: {}\nSummary: {}\n\nPayload:\n{}",
                event.id,
                event.event_seq,
                event.ts.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S"),
                event.lane,
                event.kind,
                event.summary,
                payload
            )
        })
        .unwrap_or_else(|| "No event selected.".to_string());
    let detail = Paragraph::new(detail_text)
        .block(Block::default().title("Event Detail").borders(Borders::ALL))
        .scroll((detail_scroll, 0))
        .wrap(Wrap { trim: false });
    frame.render_widget(detail, layout[1]);
}

fn event_reverse_index(
    events: &[crate::tui::projection::ProjectionEventRecord],
    event_id: &str,
) -> Option<usize> {
    events.iter().rev().position(|event| event.id == event_id)
}

fn draw_transcript_overlay(frame: &mut Frame<'_>, app: &TuiApp, scroll: u16) {
    let popup = centered_rect(92, 82, frame.area());
    frame.render_widget(Clear, popup);
    let lines = conversation_events_overlay_lines(app);
    let body = if lines.is_empty() {
        "No conversation events observed yet.".to_string()
    } else {
        lines.join("\n\n")
    };
    let widget = Paragraph::new(body)
        .block(
            Block::default()
                .title("Conversation Events (Esc closes)")
                .borders(Borders::ALL),
        )
        .scroll((scroll, 0))
        .wrap(Wrap { trim: false });
    frame.render_widget(widget, popup);
}

pub(super) fn conversation_events_overlay_lines(app: &TuiApp) -> Vec<String> {
    let Some(projection) = app.projection.as_ref() else {
        return Vec::new();
    };
    let mut lines = projection
        .durable_conversation_events()
        .map(render::render_projection_event_summary)
        .collect::<Vec<_>>();
    lines.reverse();
    lines
}

fn draw_agent_state_overlay(frame: &mut Frame<'_>, app: &TuiApp, scroll: u16) {
    let popup = centered_rect(92, 82, frame.area());
    frame.render_widget(Clear, popup);
    let widget = Paragraph::new(render::render_agent_state_text(app))
        .block(
            Block::default()
                .title("Agent State (Esc closes)")
                .borders(Borders::ALL),
        )
        .scroll((scroll, 0))
        .wrap(Wrap { trim: false });
    frame.render_widget(widget, popup);
}

fn draw_tasks_overlay(frame: &mut Frame<'_>, app: &TuiApp, selected: usize, detail_scroll: u16) {
    let popup = centered_rect(92, 80, frame.area());
    let layout = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(38), Constraint::Min(0)])
        .split(popup);
    frame.render_widget(Clear, popup);

    let items = if app.tasks.is_empty() {
        vec![ListItem::new("No active tasks")]
    } else {
        app.tasks
            .iter()
            .rev()
            .map(render::render_task)
            .map(ListItem::new)
            .collect::<Vec<_>>()
    };
    let mut state = ListState::default();
    if !app.tasks.is_empty() {
        state.select(Some(selected.min(app.tasks.len().saturating_sub(1))));
    }
    let list = List::new(items)
        .block(Block::default().title("Tasks").borders(Borders::ALL))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("> ");
    frame.render_stateful_widget(list, layout[0], &mut state);

    let detail_text = app
        .tasks
        .iter()
        .rev()
        .nth(selected)
        .map(render::render_task_detail)
        .unwrap_or_else(|| "No active task selected.".to_string());
    let detail = Paragraph::new(detail_text)
        .block(Block::default().title("Task Detail").borders(Borders::ALL))
        .scroll((detail_scroll, 0))
        .wrap(Wrap { trim: false });
    frame.render_widget(detail, layout[1]);
}

pub(super) fn turn_detail_entries(app: &TuiApp) -> Vec<(String, String)> {
    let Some(model) = &app.conversation else {
        return Vec::new();
    };
    let mut turns: Vec<_> = model.turns.values().collect();
    turns.sort_by(|a, b| b.key.cmp(&a.key));
    let mut entries: Vec<_> = model
        .inputs
        .values()
        .filter(|input| input.task_result.is_some())
        .map(|input| {
            (
                format!("pending:{}", input.message_id),
                format!(
                    "Queued task · {}",
                    input.task_result.as_ref().unwrap().task_id
                ),
            )
        })
        .collect();
    entries.extend(turns.into_iter().map(|turn| {
        (
            turn.turn_id.clone(),
            format!("{} · {:?}", turn.turn_id, turn.execution),
        )
    }));
    entries
}

fn task_result_detail(
    model: &super::conversation::ConversationModel,
    result: &holon_domain::conversation::TaskResultPresentation,
) -> String {
    let mut text = super::chat::task_result_text(result, None);
    if let Some(full) = model.task_results.get(&result.task_id) {
        text.push_str(&format!("\n\n{full}"));
    } else if let Some(error) = model.task_result_errors.get(&result.task_id) {
        text.push_str(&format!("\nResult unavailable: {error}\nEnter to retry"));
    } else {
        text.push_str("\nResult not loaded; Enter to load/retry (16-result cache).");
    }
    text
}

fn draw_turn_details_overlay(
    frame: &mut Frame<'_>,
    app: &TuiApp,
    selected_id: Option<&str>,
    scroll: u16,
) {
    let popup = centered_rect(96, 90, frame.area());
    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(5),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .split(popup);
    frame.render_widget(Clear, popup);
    let entries = turn_detail_entries(app);
    let selected = entries
        .iter()
        .position(|(id, _)| Some(id.as_str()) == selected_id)
        .unwrap_or(0);
    let mut state = ListState::default();
    state.select((!entries.is_empty()).then_some(selected));
    let list = List::new(
        entries
            .iter()
            .map(|(_, title)| ListItem::new(title.clone())),
    )
    .block(
        Block::default()
            .title("Turn details / task results")
            .borders(Borders::ALL),
    )
    .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
    .highlight_symbol("> ");
    frame.render_stateful_widget(list, layout[0], &mut state);
    let text = app
        .conversation
        .as_ref()
        .and_then(|model| {
            let id = &entries.get(selected)?.0;
            if let Some(id) = id.strip_prefix("pending:") {
                return Some(task_result_detail(
                    model,
                    model.inputs.get(id)?.task_result.as_ref()?,
                ));
            }
            let turn = model.turns.get(id)?;
            let mut text = format!(
                "{}\n{:?}\n{}\n\n",
                turn.turn_id,
                turn.execution,
                super::chat::turn_detail_summary(model, turn)
            );
            for result in turn
                .inputs
                .iter()
                .filter_map(|input| input.task_result.as_ref())
            {
                text.push_str(&task_result_detail(model, result));
                text.push_str("\n\n");
            }
            if let Some(items) = model.activities.get(id) {
                for activity in items {
                    text.push_str(&super::chat::activity_detail_text(model, activity, true));
                    text.push_str("\n\n");
                }
            } else if let Some(error) = model.detail_errors.get(id) {
                text.push_str(&format!("Details unavailable: {error}\nEnter to retry"));
            } else {
                text.push_str("Loading details…");
            }
            if model.truncated_details.contains(id) {
                text.push_str("\n[Earlier activities omitted: 300 item limit]");
            }
            Some(text)
        })
        .unwrap_or_else(|| "No turn selected.".into());
    let detail = Paragraph::new(text)
        .block(Block::default().borders(Borders::ALL))
        .scroll((scroll, 0))
        .wrap(Wrap { trim: false });
    frame.render_widget(detail, layout[1]);
    frame.render_widget(
        Paragraph::new("Up/Down: turn · Enter: fold/unfold/retry · PgUp/PgDn: details · Esc"),
        layout[2],
    );
}

fn draw_skill_catalog_overlay(
    frame: &mut Frame<'_>,
    catalog: &[SkillCatalogEntry],
    selected: usize,
    detail_scroll: u16,
) {
    let popup = centered_rect(92, 80, frame.area());
    let layout = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(42), Constraint::Min(0)])
        .split(popup);
    frame.render_widget(Clear, popup);

    let items = if catalog.is_empty() {
        vec![ListItem::new("No skills in catalog")]
    } else {
        catalog
            .iter()
            .map(|skill| {
                ListItem::new(format!(
                    "[{}] {}\n  {}",
                    skill_scope_label(skill.scope),
                    skill.name,
                    render::trim(&skill.description, 64)
                ))
            })
            .collect::<Vec<_>>()
    };
    let mut state = ListState::default();
    if !catalog.is_empty() {
        state.select(Some(selected.min(catalog.len().saturating_sub(1))));
    }
    let list = List::new(items)
        .block(
            Block::default()
                .title(format!("Skill Catalog ({})", catalog.len()))
                .borders(Borders::ALL),
        )
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("> ");
    frame.render_stateful_widget(list, layout[0], &mut state);

    let detail_text = catalog
        .get(selected)
        .map(render_skill_catalog_detail)
        .unwrap_or_else(|| "No skill selected.".to_string());
    let detail = Paragraph::new(detail_text)
        .block(
            Block::default()
                .title("Skill Detail · Up/Down select · PgUp/PgDn scroll · Esc close")
                .borders(Borders::ALL),
        )
        .scroll((detail_scroll, 0))
        .wrap(Wrap { trim: false });
    frame.render_widget(detail, layout[1]);
}

fn render_skill_catalog_detail(skill: &SkillCatalogEntry) -> String {
    let mut lines = vec![
        format!("Name: {}", skill.name),
        format!("Scope: {}", skill_scope_label(skill.scope)),
        format!("Skill id: {}", skill.skill_id),
    ];
    lines.extend([
        format!("Root: {}", skill.root_id),
        format!("Directory: {}", skill.skill_dir),
        format!("Path: {}", skill.path.display()),
    ]);
    if !skill.description.trim().is_empty() {
        lines.extend(["".into(), "Description:".into(), skill.description.clone()]);
    }
    lines.extend([
        "".into(),
        format!(
            "Use /skill-enable {} to enable this skill for the selected agent.",
            skill.name
        ),
        format!(
            "Use /skill-remove {} to remove it from the Skill Library.",
            skill.name
        ),
    ]);
    lines.join("\n")
}

fn draw_template_catalog_overlay(
    frame: &mut Frame<'_>,
    catalog: &[AgentTemplateCatalogEntry],
    selected: usize,
    detail_scroll: u16,
    mode: TemplateCatalogMode,
    pending_agent_id: Option<&str>,
) {
    let popup = centered_rect(94, 82, frame.area());
    let layout = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(44), Constraint::Min(0)])
        .split(popup);
    frame.render_widget(Clear, popup);

    let items = if catalog.is_empty() {
        vec![ListItem::new("No agent templates in catalog")]
    } else {
        catalog
            .iter()
            .map(|template| {
                ListItem::new(format!(
                    "[{}] {}\n  {}",
                    template.source.label(),
                    template.template_id,
                    render::trim(&template.description, 64)
                ))
            })
            .collect::<Vec<_>>()
    };
    let mut state = ListState::default();
    if !catalog.is_empty() {
        state.select(Some(selected.min(catalog.len().saturating_sub(1))));
    }
    let title = match mode {
        TemplateCatalogMode::Manage => format!("Agent Templates ({})", catalog.len()),
        TemplateCatalogMode::SelectForAgentCreate => pending_agent_id
            .map(|agent_id| format!("Create Agent `{agent_id}` · Select Template"))
            .unwrap_or_else(|| "Create Agent · Select Template".into()),
    };
    let list = List::new(items)
        .block(Block::default().title(title).borders(Borders::ALL))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("> ");
    frame.render_stateful_widget(list, layout[0], &mut state);

    let detail_text = catalog
        .get(selected)
        .map(render_template_catalog_detail)
        .unwrap_or_else(|| "No template selected.".to_string());
    let help = match mode {
        TemplateCatalogMode::Manage => {
            "Template Detail · Up/Down select · PgUp/PgDn scroll · g URL · i install · r remove · s sync · Esc close"
        }
        TemplateCatalogMode::SelectForAgentCreate => {
            "Template Detail · Enter create · g URL · n no template · i install · r remove · s sync · Esc cancel"
        }
    };
    let detail = Paragraph::new(detail_text)
        .block(Block::default().title(help).borders(Borders::ALL))
        .scroll((detail_scroll, 0))
        .wrap(Wrap { trim: false });
    frame.render_widget(detail, layout[1]);
}

fn render_template_catalog_detail(template: &AgentTemplateCatalogEntry) -> String {
    let mut lines = vec![
        format!("Template: {}", template.template),
        format!("Template id: {}", template.template_id),
        format!("Catalog id: {}", template.catalog_id),
        format!("Source: {}", template.source.label()),
    ];
    if !template.name.trim().is_empty() {
        lines.push(format!("Name: {}", template.name));
    }
    if let Some(path) = &template.path {
        lines.push(format!("Path: {}", path.display()));
    }
    if let Some(source_id) = &template.source_id {
        lines.push(format!("Source id: {source_id}"));
    }
    if let Some(source_url) = &template.source_url {
        lines.push(format!("Source URL: {source_url}"));
    }
    if let Some(resolved_ref) = &template.resolved_ref {
        lines.push(format!("Resolved ref: {resolved_ref}"));
    }
    if let Some(revision) = &template.resolved_revision {
        lines.push(format!("Revision: {revision}"));
    }
    if !template.included_skills.is_empty() {
        lines.push(format!("Skills: {}", template.included_skills.join(", ")));
    }
    if !template.description.trim().is_empty() {
        lines.extend([
            "".into(),
            "Description:".into(),
            template.description.clone(),
        ]);
    }
    lines.extend([
        "".into(),
        "Enter selects this template when creating an agent.".into(),
        "Use g to paste a GitHub template URL directly.".into(),
        "Use i/r/s to install, remove user_global templates, or sync remote sources.".into(),
    ]);
    lines.join("\n")
}

fn skill_scope_label(scope: SkillScope) -> &'static str {
    match scope {
        SkillScope::Agent => "agent",
        SkillScope::Workspace => "workspace",
        SkillScope::UserGlobal => "user_global",
    }
}

fn draw_model_picker_overlay(
    frame: &mut Frame<'_>,
    app: &TuiApp,
    provider: Option<&str>,
    filter: &str,
    selected: usize,
) {
    let popup = centered_rect(92, 80, frame.area());
    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(0),
            Constraint::Length(4),
        ])
        .split(popup);
    frame.render_widget(Clear, popup);

    let filter_text = if filter.is_empty() {
        "Filter: ".to_string()
    } else {
        format!("Filter: {filter}")
    };
    let title = provider
        .map(|provider| format!("Model · provider:{provider}"))
        .unwrap_or_else(|| "Model · providers".to_string());
    let filter_widget =
        Paragraph::new(filter_text).block(Block::default().title(title).borders(Borders::ALL));
    frame.render_widget(filter_widget, layout[0]);

    let rows = crate::tui::model_picker::model_picker_rows(
        app.selected_agent_summary(),
        &app.model_availability,
        provider,
        filter,
    );
    let items = if rows.is_empty() {
        let message = provider
            .map(|provider| {
                format!("No runtime-provided models for provider {provider} match the filter")
            })
            .unwrap_or_else(|| "No runtime-provided model providers match the filter".to_string());
        vec![ListItem::new(message)]
    } else {
        rows.iter()
            .map(|row| {
                let status = if row.available { " " } else { "!" };
                ListItem::new(format!("{status} {}\n  {}", row.title, row.detail))
            })
            .collect::<Vec<_>>()
    };
    let mut state = ListState::default();
    if !rows.is_empty() {
        state.select(Some(selected.min(rows.len().saturating_sub(1))));
    }
    let list = List::new(items)
        .block(
            Block::default()
                .title(if provider.is_some() {
                    "Models"
                } else {
                    "Providers"
                })
                .borders(Borders::ALL),
        )
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("> ");
    frame.render_stateful_widget(list, layout[1], &mut state);

    let current = app
        .selected_agent_summary()
        .map(render::render_model_status)
        .unwrap_or_else(|| "model: <no agent selected>".into());
    let help = Paragraph::new(format!(
        "{current}\nType to filter, Backspace edits, Up/Down moves, Enter selects, Esc {}",
        if provider.is_some() {
            "goes back"
        } else {
            "cancels"
        }
    ))
    .block(Block::default().borders(Borders::ALL))
    .wrap(Wrap { trim: false });
    frame.render_widget(help, layout[2]);
}

fn draw_model_effort_picker_overlay(
    frame: &mut Frame<'_>,
    app: &TuiApp,
    model: &str,
    options: &[String],
    selected: usize,
) {
    let popup = centered_rect(70, 42, frame.area());
    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(0),
            Constraint::Length(3),
        ])
        .split(popup);
    frame.render_widget(Clear, popup);

    let header = Paragraph::new(format!("Model: {model}")).block(
        Block::default()
            .title("Reasoning Effort")
            .borders(Borders::ALL),
    );
    frame.render_widget(header, layout[0]);

    let items = std::iter::once("inherit")
        .chain(options.iter().map(String::as_str))
        .map(|option| {
            let detail = if option == "inherit" {
                "use provider/runtime default"
            } else {
                "force reasoning effort"
            };
            ListItem::new(format!("{option}\n  {detail}"))
        })
        .collect::<Vec<_>>();
    let mut state = ListState::default();
    state.select(Some(selected.min(options.len())));
    let list = List::new(items)
        .block(Block::default().title("Effort").borders(Borders::ALL))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("> ");
    frame.render_stateful_widget(list, layout[1], &mut state);

    let current = app
        .selected_agent_summary()
        .map(render::render_model_status)
        .unwrap_or_else(|| "model: <no agent selected>".into());
    let help = Paragraph::new(format!(
        "{current}\nUp/Down moves, Enter confirms, Esc goes back"
    ))
    .block(Block::default().borders(Borders::ALL))
    .wrap(Wrap { trim: false });
    frame.render_widget(help, layout[2]);
}

fn draw_large_text_overlay(frame: &mut Frame<'_>, title: &str, text: &str, scroll: u16) {
    let popup = centered_rect(90, 80, frame.area());
    frame.render_widget(Clear, popup);
    let widget = Paragraph::new(text.to_string())
        .block(Block::default().title(title).borders(Borders::ALL))
        .scroll((scroll, 0))
        .wrap(Wrap { trim: false });
    frame.render_widget(widget, popup);
}

fn draw_help_overlay(frame: &mut Frame<'_>, scroll: u16) {
    let popup = centered_rect(88, 80, frame.area());
    frame.render_widget(Clear, popup);
    let mut help_lines = [
        "Main View",
        "  Type directly into the composer",
        "  Enter sends the current draft",
        "  Shift+Enter inserts a new line",
        "  Prefix with / to run a local TUI command",
        "  Esc clears the current draft",
        "",
        "Input History (composer must be empty)",
        "  Up browse older input history",
        "  Down browse newer input history",
        "",
        "Editing Shortcuts (work when composer has content)",
        "  Up/Down move cursor between composer lines",
        "  Ctrl+A move cursor to start",
        "  Ctrl+E move cursor to end",
        "  Ctrl+B move cursor left",
        "  Ctrl+F move cursor right",
        "  Ctrl+K delete to end of line",
        "  Ctrl+U delete to start of line",
        "  Ctrl+W delete previous word",
        "  Ctrl+H delete previous character (backspace)",
        "  Ctrl+D delete next character",
        "",
        "Overlays",
        "  Esc closes the current overlay",
        "  Ctrl+O starts overlay shortcuts from the main view",
        "  Ctrl+O H help, A agents, T tasks, S state",
        "  Ctrl+O D turn/tool details and task results",
        "  Ctrl+O C conversation, E events, M model, K selected-agent skills",
        "",
        "Quick Help",
        "  ? open this help when the composer is empty",
        "",
        "Scrolling",
        "  PgUp/PgDn scroll the active text view (Mac laptops: Fn+Up/Fn+Down)",
        "  Home/End jump to top/bottom (Mac laptops: Fn+Left/Fn+Right)",
        "",
        "Exit",
        "  Ctrl+C quit",
    ]
    .into_iter()
    .map(str::to_string)
    .collect::<Vec<_>>();
    help_lines.extend(["".into()]);
    help_lines.extend(crate::tui::input::slash_help_lines());
    help_lines.extend(["".into(), "Default Keymap".into()]);
    help_lines.extend(
        crate::tui::keymap::DEFAULT_BINDING_HINTS
            .iter()
            .map(|hint| {
                format!(
                    "  {}: {} ({})",
                    hint.context.label(),
                    hint.action,
                    hint.keys
                )
            }),
    );
    let help = help_lines.join("\n");
    let widget = Paragraph::new(help)
        .block(Block::default().title("Help").borders(Borders::ALL))
        .scroll((scroll, 0))
        .wrap(Wrap { trim: false });
    frame.render_widget(widget, popup);
}

fn draw_input_modal(
    frame: &mut Frame<'_>,
    title: &str,
    help: &str,
    composer: &ComposerState,
    width_percent: u16,
    height_rows: u16,
) {
    let popup = centered_rect_rows(width_percent, height_rows, frame.area());
    frame.render_widget(Clear, popup);
    let text = format!("{help}\n\n{}", composer.as_str());
    let widget = Paragraph::new(text)
        .block(Block::default().title(title).borders(Borders::ALL))
        .wrap(Wrap { trim: false });
    frame.render_widget(widget, popup);

    let prefix = format!("{help}\n\n{}", &composer.as_str()[..composer.cursor()]);
    let (x, y) = modal_cursor_position(popup, &prefix);
    frame.set_cursor_position(ratatui::layout::Position { x, y });
}

fn modal_cursor_position(area: Rect, rendered_prefix: &str) -> (u16, u16) {
    let input_width = area.width.saturating_sub(2).max(1);
    let lines = rendered_prefix.split('\n').collect::<Vec<_>>();
    let wrapped_rows_before = lines
        .iter()
        .take(lines.len().saturating_sub(1))
        .map(|line| wrapped_rows(line, input_width))
        .sum::<u16>();
    let last_line = lines.last().copied().unwrap_or("");
    let last_line_width = display_width(last_line);
    let soft_wrap_row = if last_line_width == 0 {
        0
    } else {
        last_line_width.saturating_sub(1) / input_width
    };
    let column = if last_line_width == 0 {
        0
    } else {
        last_line_width - soft_wrap_row * input_width
    };
    let max_x = area.x + area.width.saturating_sub(2);
    let max_y = area.y + area.height.saturating_sub(2);
    (
        (area.x + 1 + column).min(max_x),
        (area.y + 1 + wrapped_rows_before + soft_wrap_row).min(max_y),
    )
}

fn wrapped_rows(line: &str, visible_line_width: u16) -> u16 {
    let line_width = display_width(line);
    let rows = (line_width + visible_line_width.saturating_sub(1)) / visible_line_width;
    rows.max(1)
}

fn display_width(text: &str) -> u16 {
    UnicodeWidthStr::width(text).min(u16::MAX as usize) as u16
}

fn draw_delete_confirm_overlay(
    frame: &mut Frame<'_>,
    app: &TuiApp,
    agent_id: &str,
    cascade_supervised_children: bool,
) {
    let popup = centered_rect(70, 40, frame.area());
    frame.render_widget(Clear, popup);

    let cascade_note = if cascade_supervised_children {
        "  (cascade supervised children)"
    } else {
        ""
    };
    let text = format!(
        "Delete agent `{agent_id}`?\n\n\
         This permanently removes the agent identity, home directory,\n\
         workspaces, and all runtime state. This cannot be undone.\n\
         \n\
         Press [y] to confirm or [n]/Esc to cancel.{cascade_note}"
    );
    let block = Block::default()
        .title(format!(" Confirm Delete {cascade_note}"))
        .borders(Borders::ALL)
        .style(Style::default().fg(Color::Red));
    let paragraph = Paragraph::new(text)
        .block(block)
        .wrap(Wrap { trim: false })
        .alignment(Alignment::Left);
    frame.render_widget(paragraph, popup);

    // Keep agent list fresh so [deleting] markers appear promptly.
    let _ = app;
}

pub(super) fn centered_rect(width_percent: u16, height_percent: u16, area: Rect) -> Rect {
    let width_percent = width_percent.min(100);
    let height_percent = height_percent.min(100);
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - height_percent) / 2),
            Constraint::Percentage(height_percent),
            Constraint::Percentage((100 - height_percent) / 2),
        ])
        .split(area);
    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - width_percent) / 2),
            Constraint::Percentage(width_percent),
            Constraint::Percentage((100 - width_percent) / 2),
        ])
        .split(vertical[1]);
    horizontal[1]
}

pub(super) fn centered_rect_rows(width_percent: u16, height_rows: u16, area: Rect) -> Rect {
    let width_percent = width_percent.min(100);
    let height_rows = height_rows.clamp(1, area.height.max(1));
    let top = area.height.saturating_sub(height_rows) / 2;
    let bottom = area.height.saturating_sub(height_rows).saturating_sub(top);
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(top),
            Constraint::Length(height_rows),
            Constraint::Length(bottom),
        ])
        .split(area);
    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - width_percent) / 2),
            Constraint::Percentage(width_percent),
            Constraint::Percentage((100 - width_percent) / 2),
        ])
        .split(vertical[1]);
    horizontal[1]
}
