use gpui::{App, Context, Empty, Entity, Render, Subscription, Window};
use project::{Event, Project};
use ui::{Button, Clickable, Tooltip, prelude::*};
use util::rel_path::RelPath;
use workspace::{HideStatusItem, ItemHandle, StatusItemView};

pub(crate) struct PlatformIo {
    visible: bool,
    _subscription: Subscription,
}

impl PlatformIo {
    pub(crate) fn new(project: &Entity<Project>, cx: &mut Context<Self>) -> Self {
        Self {
            visible: has_platformio_project(project.read(cx), cx),
            _subscription: cx.subscribe(project, |this, project, event: &Event, cx| {
                if matches!(
                    event,
                    Event::WorktreeAdded(_)
                        | Event::WorktreeRemoved(_)
                        | Event::WorktreeUpdatedEntries(..)
                ) {
                    let visible = has_platformio_project(project.read(cx), cx);
                    if this.visible != visible {
                        this.visible = visible;
                        cx.notify();
                    }
                }
            }),
        }
    }
}

fn has_platformio_project(project: &Project, cx: &App) -> bool {
    if !project.is_local() {
        return false;
    }
    let Ok(path) = RelPath::from_unix_str("platformio.ini") else {
        return false;
    };
    let mut roots = project.visible_worktrees(cx);
    let Some(root) = roots.next() else {
        return false;
    };
    // A named task resolves its working directory from the active worktree.
    // Avoid offering hardware actions when the target root is ambiguous.
    roots.next().is_none()
        && root
            .read(cx)
            .entry_for_path(path)
            .is_some_and(|entry| entry.is_file())
}

impl Render for PlatformIo {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return Empty.into_any_element();
        }
        let mut controls = h_flex();
        for (label, task) in [
            ("PIO", "PlatformIO: Project Tasks"),
            ("Environment", "PlatformIO: Select environment"),
            ("Build", "PlatformIO: Build"),
            ("Upload", "PlatformIO: Upload"),
        ] {
            controls = controls.child(
                Button::new(task, label)
                    .label_size(LabelSize::Small)
                    .tooltip(Tooltip::text(task))
                    .on_click(move |_, window, cx| {
                        window.dispatch_action(
                            Box::new(tasks_ui::Spawn::ByName {
                                task_name: task.to_string(),
                                reveal_target: None,
                            }),
                            cx,
                        );
                    }),
            );
        }
        controls.into_any_element()
    }
}

impl StatusItemView for PlatformIo {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }
}
