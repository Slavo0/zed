use fs::{Fs, PathEventKind};
use futures::StreamExt as _;
use gpui::{App, Context, Empty, Entity, Render, SharedString, Subscription, Task, Window};
use project::{Event, Project};
use std::{
    ffi::OsStr,
    io::{self, Read as _},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use ui::{Button, Clickable, Tooltip, prelude::*};
use util::{ResultExt as _, paths::SanitizedPath, rel_path::RelPath};
use workspace::{HideStatusItem, ItemHandle, StatusItemView};

pub(crate) struct PlatformIo {
    environment: Option<SharedString>,
    root: Option<Arc<Path>>,
    watch_task: Option<Task<()>>,
    _subscription: Subscription,
}

impl PlatformIo {
    pub(crate) fn new(project: &Entity<Project>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            environment: None,
            root: None,
            watch_task: None,
            _subscription: cx.subscribe(project, |this, project, event: &Event, cx| {
                if matches!(
                    event,
                    Event::WorktreeAdded(_)
                        | Event::WorktreeRemoved(_)
                        | Event::WorktreeUpdatedEntries(..)
                ) {
                    this.update_project(&project, cx);
                }
            }),
        };
        this.update_project(project, cx);
        this
    }

    fn update_project(&mut self, project: &Entity<Project>, cx: &mut Context<Self>) {
        let project = project.read(cx);
        let root = platformio_root(project, cx);
        if root == self.root {
            return;
        }

        if self.environment.take().is_some() {
            log::debug!("PlatformIO active environment: None");
        }
        self.root = root.clone();
        let fs = project.fs().clone();
        self.watch_task = root.map(|root| {
            let (sender, receiver) = smol::channel::bounded(1);
            let watcher = cx.background_spawn(watch_environment(fs, root, sender));
            cx.spawn(async move |this, cx| {
                let _watcher = watcher;
                while let Ok(environment) = receiver.recv().await {
                    if this
                        .update(cx, |this, cx| {
                            if this.environment != environment {
                                log::debug!("PlatformIO active environment: {environment:?}");
                                this.environment = environment;
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
        });
        cx.notify();
    }
}

fn platformio_root(project: &Project, cx: &App) -> Option<Arc<Path>> {
    if !project.is_local() {
        return None;
    }
    let path = RelPath::from_unix_str("platformio.ini").ok()?;
    let mut roots = project.visible_worktrees(cx);
    let worktree = roots.next()?;
    let root = worktree.read(cx);
    // A named task resolves its working directory from the active worktree.
    // Avoid offering hardware actions when the target root is ambiguous.
    if roots.next().is_some()
        || !root.entry_for_path(path).is_some_and(|entry| entry.is_file())
    {
        return None;
    }
    Some(root.abs_path())
}

async fn watch_environment(
    fs: Arc<dyn Fs>,
    root: Arc<Path>,
    sender: smol::channel::Sender<Option<SharedString>>,
) {
    let config_file = root.join("platformio.ini");
    let selection_dir = root.join(".pio");
    let selection_file = selection_dir.join("zed-env");
    let watched_paths = [&config_file, &selection_dir, &selection_file].map(|path| folded_path(path));
    let watched_names = ["platformio.ini", ".pio", "zed-env"].map(OsStr::new);

    // On Windows a root watch includes the whole subtree, even when .pio is
    // ignored or gets created after the status bar starts watching.
    let (mut events, _) = fs.watch(&root, Duration::from_millis(100)).await;
    loop {
        let environment = read_environment(fs.as_ref(), &config_file, &selection_file)
            .await
            .log_err()
            .flatten();
        if sender.send(environment).await.is_err() {
            return;
        }
        loop {
            let Some(changes) = events.next().await else {
                return;
            };
            if changes.iter().any(|change| {
                change.kind == Some(PathEventKind::Rescan)
                    || (change.path.file_name().is_some_and(|name| {
                        watched_names.iter().any(|target| name.eq_ignore_ascii_case(target))
                    }) && watched_paths.contains(&folded_path(&change.path)))
            }) {
                break;
            }
        }
    }
}

fn folded_path(path: &Path) -> String {
    SanitizedPath::new(path)
        .as_path()
        .components()
        .collect::<PathBuf>()
        .to_string_lossy()
        .to_lowercase()
}

async fn read_environment(
    fs: &dyn Fs,
    config_file: &Path,
    selection_file: &Path,
) -> anyhow::Result<Option<SharedString>> {
    let config = read_small_file(fs, config_file, 256 * 1024).await?;
    let selection = read_small_file(fs, selection_file, 1024).await?;
    Ok(active_environment(&config, &selection).map(SharedString::from))
}

async fn read_small_file(fs: &dyn Fs, path: &Path, limit: u64) -> anyhow::Result<String> {
    let file = match fs.open_sync(path).await {
        Ok(file) => file,
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(String::new());
        }
        Err(error) => return Err(error),
    };
    let mut contents = String::new();
    file.take(limit + 1).read_to_string(&mut contents)?;
    anyhow::ensure!(
        contents.len() as u64 <= limit,
        "PlatformIO input exceeds {limit} bytes"
    );
    Ok(contents)
}

fn active_environment<'a>(config: &'a str, selection: &'a str) -> Option<&'a str> {
    let first_name = |value: &'a str| {
        value
            .split(|character: char| character == ',' || character.is_whitespace())
            .find(|name| !name.is_empty())
    };
    let mut environments = Vec::new();
    let mut first_default = None;
    let mut in_platformio = false;
    let mut reading_defaults = false;
    let mut option_indent = None;
    for line in config.trim_start_matches('\u{feff}').lines() {
        let comment = line
            .char_indices()
            .find(|&(index, character)| {
                matches!(character, ';' | '#')
                    && (index == 0 || line[..index].ends_with(char::is_whitespace))
            })
            .map_or(line.len(), |(index, _)| index);
        let value = line[..comment].trim();
        if value.is_empty() {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if option_indent.is_some_and(|previous_indent| indent > previous_indent) {
            if reading_defaults && first_default.is_none() {
                first_default = first_name(value);
            }
            continue;
        }
        reading_defaults = false;
        option_indent = None;
        if let Some(section) = value
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
        {
            let section = section.trim();
            in_platformio = section == "platformio";
            if let Some(name) = section.strip_prefix("env:").filter(|name| !name.is_empty()) {
                environments.push(name);
            }
        } else if let Some((key, value)) = value.split_once(['=', ':']) {
            option_indent = Some(indent);
            reading_defaults = in_platformio && key.trim().eq_ignore_ascii_case("default_envs");
            if reading_defaults {
                first_default = first_name(value);
            }
        }
    }

    let selection = selection.trim_start_matches('\u{feff}').trim();
    let requested = (!selection.is_empty())
        .then_some(selection)
        .or(first_default)
        .or(environments.first().copied())?;
    environments.contains(&requested).then_some(requested)
}

impl Render for PlatformIo {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if self.root.is_none() {
            return Empty.into_any_element();
        }

        let environment = self.environment.clone().unwrap_or_else(|| "Environment".into());

        h_flex()
            .child(
                Button::new("platformio-project-tasks", "PIO")
                    .size(ButtonSize::Compact)
                    .label_size(LabelSize::Small)
                    .tooltip(Tooltip::text("PlatformIO: Project Tasks"))
                    .on_click(spawn_platformio_task("PlatformIO: Project Tasks")),
            )
            .child(
                Button::new("platformio-environment", environment)
                    .size(ButtonSize::Compact)
                    .label_size(LabelSize::Small)
                    .tooltip(Tooltip::text("PlatformIO: Select environment"))
                    .on_click(spawn_platformio_task("PlatformIO: Select environment")),
            )
            .child(
                IconButton::new("platformio-build", IconName::Check)
                    .size(ButtonSize::Compact)
                    .icon_size(IconSize::Small)
                    .aria_label("PlatformIO: Build")
                    .tooltip(Tooltip::text("PlatformIO: Build"))
                    .on_click(spawn_platformio_task("PlatformIO: Build")),
            )
            .child(
                IconButton::new("platformio-upload", IconName::ArrowRight)
                    .size(ButtonSize::Compact)
                    .icon_size(IconSize::Small)
                    .aria_label("PlatformIO: Upload")
                    .tooltip(Tooltip::text("PlatformIO: Upload"))
                    .on_click(spawn_platformio_task("PlatformIO: Upload")),
            )
            .into_any_element()
    }
}

fn spawn_platformio_task(task: &'static str) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) {
    move |_, window, cx| {
        window.dispatch_action(
            Box::new(tasks_ui::Spawn::ByName {
                task_name: task.to_string(),
                reveal_target: None,
            }),
            cx,
        );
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

#[cfg(test)]
mod tests {
    use super::active_environment;

    #[test]
    fn resolves_platformio_environment() {
        let config = "\u{feff}[platformio]\r\ndefault_envs =\r\n    second-board, first.board\r\n[env:first.board]\r\n[env:second-board] ; target\r\n";
        assert_eq!(active_environment(config, ""), Some("second-board"));
        assert_eq!(active_environment(config, " first.board\r\n"), Some("first.board"));
        assert_eq!(active_environment(config, "removed"), None);
        assert_eq!(active_environment("[env]\n[env:helloworld] ; lab\n[env:other]", ""), Some("helloworld"));
        assert_eq!(active_environment("[env]\n; [env:disabled]", ""), None);
    }
}
