//! Shows the build errors of the last .NET build in a dock panel.
//!
//! Every `dotnet` or `msbuild` task that runs in a terminal is picked up when it exits, including
//! builds, runs and test runs started from the F5 dialog and the build step of debug sessions.

use std::sync::Arc;

use anyhow::Result;
use gpui::{
    Action, App, AsyncWindowContext, Context, Entity, EventEmitter, FocusHandle, Focusable,
    Pixels, Render, SharedString, Subscription, WeakEntity, Window, actions, px,
};
use task::SpawnInTerminal;
use ui::{ListItem, ListItemSpacing, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

use crate::msbuild::{self, BuildDiagnostic, BuildSummary};

const PANEL_KEY: &str = "BuildErrorsPanel";

actions!(
    build_errors_panel,
    [
        /// Toggles focus on the build errors panel.
        ToggleFocus
    ]
);

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<BuildErrorsPanel>(window, cx);
        });
    })
    .detach();
}

struct LastBuild {
    label: SharedString,
    success: bool,
    summary: BuildSummary,
}

pub struct BuildErrorsPanel {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    position: DockPosition,
    last_build: Option<LastBuild>,
    _subscriptions: Vec<Subscription>,
}

impl BuildErrorsPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |_, window, cx| {
            let workspace_entity = cx.entity();
            cx.new(|cx| {
                let subscription =
                    cx.subscribe_in(&workspace_entity, window, Self::handle_workspace_event);
                Self {
                    focus_handle: cx.focus_handle(),
                    workspace: workspace_entity.downgrade(),
                    position: DockPosition::Bottom,
                    last_build: None,
                    _subscriptions: vec![subscription],
                }
            })
        })
    }

    fn handle_workspace_event(
        &mut self,
        _: &Entity<Workspace>,
        event: &workspace::Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let workspace::Event::TaskOutput {
            task,
            output,
            success,
        } = event
            && is_build_task(task)
        {
            self.task_exited(task, output, *success, window, cx);
        }
    }

    fn task_exited(
        &mut self,
        task: &SpawnInTerminal,
        output: &Arc<str>,
        success: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let summary = msbuild::parse(output, task.cwd.as_deref());
        let has_errors = !summary.errors.is_empty();
        self.last_build = Some(LastBuild {
            label: task.label.clone().into(),
            success,
            summary,
        });
        cx.notify();

        if has_errors {
            // Opening the panel updates this entity, so it can't happen during this update.
            let workspace = self.workspace.clone();
            window.defer(cx, move |window, cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        workspace.open_panel::<BuildErrorsPanel>(window, cx)
                    })
                    .log_err();
            });
        }
    }

    fn open_error(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(error) = self
            .last_build
            .as_ref()
            .and_then(|build| build.summary.errors.get(index))
        else {
            return;
        };
        let Some(path) = error.path.clone() else {
            return;
        };
        let line = error.line.unwrap_or(1);
        let column = error.column.unwrap_or(1);
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            crate::open_location(workspace, path, line, column, cx).await
        })
        .detach_and_log_err(cx);
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let status: AnyElement = match &self.last_build {
            None => Label::new("Build errors from .NET builds, runs and test runs show up here.")
                .color(Color::Muted)
                .into_any_element(),
            Some(build) => {
                let errors = build.summary.errors.len();
                let warnings = build.summary.warning_count;
                let (icon, color, text) = if errors > 0 {
                    (
                        IconName::XCircle,
                        Color::Error,
                        format!("{errors} {}", plural(errors, "error")),
                    )
                } else if build.success {
                    (IconName::Check, Color::Success, "No build errors".into())
                } else {
                    (
                        IconName::Info,
                        Color::Muted,
                        "No build errors found. Check the terminal for other failures.".into(),
                    )
                };
                let text = if warnings > 0 {
                    format!("{text} · {warnings} {}", plural(warnings, "warning"))
                } else {
                    text
                };
                h_flex()
                    .gap_1()
                    .child(Icon::new(icon).size(IconSize::Small).color(color))
                    .child(Label::new(text).color(color))
                    .child(
                        Label::new(build.label.clone())
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    )
                    .into_any_element()
            }
        };

        h_flex()
            .p_2()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(status)
    }

    fn render_error(
        &self,
        index: usize,
        error: &BuildDiagnostic,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let file_name = error.path.as_ref().and_then(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        });
        let location = match (&file_name, error.line, error.column) {
            (Some(file_name), Some(line), Some(column)) => format!("{file_name}({line},{column})"),
            (Some(file_name), Some(line), None) => format!("{file_name}({line})"),
            (Some(file_name), None, _) => file_name.clone(),
            (None, _, _) => String::new(),
        };
        let project_name = error.project.as_ref().and_then(|project| {
            project
                .file_stem()
                .map(|name| name.to_string_lossy().into_owned())
        });
        let details = [Some(error.code.clone()), Some(location), project_name]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        let tooltip: Option<SharedString> = error.path.as_ref().map(|path| {
            match error.line {
                Some(line) => format!("Go to {}:{line}", path.display()),
                None => format!("Open {}", path.display()),
            }
            .into()
        });

        ListItem::new(("build-error", index))
            .spacing(ListItemSpacing::Sparse)
            .start_slot(
                Icon::new(IconName::XCircle)
                    .size(IconSize::Small)
                    .color(Color::Error),
            )
            .child(
                v_flex()
                    .w_full()
                    .child(Label::new(error.message.clone()))
                    .child(
                        Label::new(details)
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .buffer_font(cx),
                    ),
            )
            .when_some(tooltip, |item, tooltip| {
                item.tooltip(Tooltip::text(tooltip))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_error(index, window, cx);
                    }))
            })
    }
}

/// Whether the task runs `dotnet` or `msbuild`, possibly through a shell.
fn is_build_task(task: &SpawnInTerminal) -> bool {
    std::iter::once(task.command_label.as_str())
        .chain(task.command.as_deref())
        .chain(task.args.iter().map(String::as_str))
        .any(|part| {
            part.split(|character: char| !character.is_ascii_alphanumeric() && character != '.')
                .any(|word| {
                    let word = word.to_ascii_lowercase();
                    let word = word.strip_suffix(".exe").unwrap_or(&word);
                    word == "dotnet" || word == "msbuild"
                })
        })
}

fn plural(count: usize, word: &str) -> String {
    if count == 1 {
        word.to_string()
    } else {
        format!("{word}s")
    }
}

impl EventEmitter<PanelEvent> for BuildErrorsPanel {}

impl Focusable for BuildErrorsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Panel for BuildErrorsPanel {
    fn persistent_name() -> &'static str {
        "BuildErrorsPanel"
    }

    fn panel_key() -> &'static str {
        PANEL_KEY
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        self.position
    }

    fn position_is_valid(&self, _: DockPosition) -> bool {
        true
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        self.position = position;
        cx.notify();
    }

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        match self.position {
            DockPosition::Bottom => px(240.),
            DockPosition::Left | DockPosition::Right => px(380.),
        }
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::ToolHammer)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Build Errors")
    }

    fn icon_label(&self, _: &Window, _: &App) -> Option<String> {
        self.last_build
            .as_ref()
            .map(|build| build.summary.errors.len())
            .filter(|errors| *errors > 0)
            .map(|errors| errors.to_string())
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        9
    }
}

impl Render for BuildErrorsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let errors = self
            .last_build
            .as_ref()
            .map(|build| {
                build
                    .summary
                    .errors
                    .iter()
                    .enumerate()
                    .map(|(index, error)| self.render_error(index, error, cx).into_any_element())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        v_flex()
            .key_context("BuildErrorsPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(self.render_header(cx))
            .child(
                v_flex()
                    .id("build-errors")
                    .flex_1()
                    .overflow_y_scroll()
                    .py_1()
                    .children(errors),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_build_task() {
        let task = |command: &str, args: &[&str]| SpawnInTerminal {
            command: Some(command.into()),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            ..SpawnInTerminal::default()
        };
        assert!(is_build_task(&task("dotnet", &["build"])));
        assert!(is_build_task(&task("/bin/zsh", &["-i", "-c", "dotnet run --project \"a\""])));
        assert!(is_build_task(&task("/usr/local/share/dotnet/dotnet", &["test"])));
        assert!(!is_build_task(&task("cargo", &["build"])));
        assert!(!is_build_task(&task("npm", &["run", "dotnetify"])));
    }
}
