use fs::{Fs, PathEventKind};
use futures::StreamExt as _;
use gpui::{App, Context, Empty, Entity, Render, SharedString, Subscription, Task, Window};
use project::{Event, Project, WorktreeId, task_inventory::Inventory, task_store::TaskSettingsLocation};
use settings::SettingsLocation;
use std::{
    ffi::OsStr,
    io::{self, Read as _},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use ui::{Button, ButtonLike, Clickable, Tooltip, prelude::*};
use util::{ResultExt as _, paths::SanitizedPath, rel_path::RelPath};
use workspace::{HideStatusItem, ItemHandle, StatusItemView};

pub(crate) struct PlatformIo {
    environment: Option<SharedString>,
    port: Option<SharedString>,
    root: Option<(WorktreeId, Arc<Path>)>,
    ready: bool,
    watch_task: Option<Task<()>>,
    _subscription: Subscription,
}

impl PlatformIo {
    pub(crate) fn new(project: &Entity<Project>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            environment: None,
            root: None,
            port: None,
            ready: false,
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

        let inventory = project.task_store().read(cx).task_inventory().cloned();
        let fs = project.fs().clone();
        self.watch_task = None;
        if self.ready && let (Some((id, _)), Some(inventory)) = (&self.root, &inventory) {
            set_profile(inventory, *id, None, cx);
        }
        self.ready = false;
        self.environment = None;
        self.port = None;
        self.root = root.clone();
        cx.notify();
        let (Some((id, root)), Some(inventory), Some(parent)) =
            (root, inventory, paths::config_dir().parent())
        else {
            return;
        };
        let profile = parent.join("ZedPlatformIO");
        let load = cx.background_spawn({
            let fs = fs.clone();
            async move {
                let tasks = read_small_file(fs.as_ref(), &profile.join("tasks.json"), 256 * 1024).await?;
                let debug = read_small_file(fs.as_ref(), &profile.join("debug.json"), 64 * 1024).await?;
                anyhow::Ok((tasks, debug))
            }
        });
        self.watch_task = Some(cx.spawn(async move |this, cx| {
            let Some((tasks, debug)) = load.await.log_err() else {
                return;
            };
            if tasks.trim().is_empty() {
                return;
            }
            let ready = this.update(cx, |this, cx| {
                this.ready = set_profile(&inventory, id, Some((&tasks, &debug)), cx);
                cx.notify();
                this.ready
            });
            if !matches!(ready, Ok(true)) {
                return;
            }
            let (sender, receiver) = smol::channel::bounded(1);
            let _watcher = cx.background_spawn(watch_environment(fs, root, sender));
            while let Ok((environment, port)) = receiver.recv().await {
                if this.update(cx, |this, cx| {
                    if this.environment != environment || this.port != port {
                        log::debug!("PlatformIO active environment: {environment:?}, port: {port:?}");
                        this.environment = environment;
                        this.port = port;
                        cx.notify();
                    }
                }).is_err() {
                    break;
                }
            }
        }));
    }
}

fn set_profile(
    inventory: &Entity<Inventory>,
    id: WorktreeId,
    profile: Option<(&str, &str)>,
    cx: &mut App,
) -> bool {
    inventory.update(cx, |inventory, cx| {
        let location = || TaskSettingsLocation::Worktree(SettingsLocation {
            worktree_id: id,
            path: RelPath::empty(),
        });
        let (tasks, debug) = profile.unzip();
        let valid = inventory.update_file_based_tasks(location(), tasks).log_err().is_some()
            && inventory.platformio_worktree() == Some(id);
        if !valid && tasks.is_some() {
            inventory.update_file_based_tasks(location(), None).log_err();
        }
        inventory.update_file_based_scenarios(
            location(),
            debug.filter(|json| valid && !json.trim().is_empty()),
        ).log_err();
        log::debug!("PlatformIO project controls enabled: {valid}");
        cx.notify();
        valid
    })
}

fn platformio_root(project: &Project, cx: &App) -> Option<(WorktreeId, Arc<Path>)> {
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
    Some((root.id(), root.abs_path()))
}

type Target = (Option<SharedString>, Option<SharedString>);

async fn watch_environment(
    fs: Arc<dyn Fs>,
    root: Arc<Path>,
    sender: smol::channel::Sender<Target>,
) {
    let config_file = root.join("platformio.ini");
    let selection_dir = root.join(".pio");
    let selection_file = selection_dir.join("zed-env");
    let port_file = selection_dir.join("zed-port");
    let watched_paths = [&config_file, &selection_dir, &selection_file, &port_file]
        .map(|path| folded_path(path));
    let watched_names = ["platformio.ini", ".pio", "zed-env", "zed-port"].map(OsStr::new);

    // On Windows a root watch includes the whole subtree, even when .pio is
    // ignored or gets created after the status bar starts watching.
    let (mut events, _) = fs.watch(&root, Duration::from_millis(100)).await;
    loop {
        let environment = read_environment(fs.as_ref(), &config_file, &selection_file)
            .await
            .log_err()
            .flatten();
        let port = read_small_file(fs.as_ref(), &port_file, 64).await.log_err()
            .and_then(|value| {
                let port = value.trim();
                let digits = port.strip_prefix("COM")?;
                (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
                    .then(|| SharedString::from(port))
            });
        if sender.send((environment, port)).await.is_err() {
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
        if !self.ready {
            return Empty.into_any_element();
        }
        let environment = self.environment.as_ref()
            .map(|name| SharedString::from(format!("env:{name}")))
            .unwrap_or_else(|| "Environment".into());
        let port = self.port.clone().unwrap_or_else(|| "Auto".into());
        let mut controls = h_flex().child(
            Button::new("platformio-project-tasks", "PIO")
                .size(ButtonSize::Compact)
                .label_size(LabelSize::Small)
                .tooltip(Tooltip::text("PlatformIO: Project Tasks"))
                .on_click(spawn_platformio_task("PlatformIO: Project Tasks")),
        );
        for (task, icon) in [
            ("PlatformIO: Home", "icons/pio_home.svg"),
            ("PlatformIO: Build", "icons/check.svg"),
            ("PlatformIO: Upload", "icons/arrow_right.svg"),
            ("PlatformIO: Clean", "icons/trash.svg"),
            ("PlatformIO: Test (embedded tests may flash hardware)", "icons/pio_test.svg"),
            ("PlatformIO: Monitor", "icons/pio_plug.svg"),
            ("PlatformIO: New Terminal", "icons/terminal.svg"),
        ] {
            controls = controls.child(
                ButtonLike::new(task)
                    .size(ButtonSize::Compact)
                    .aria_label(task)
                    .tooltip(Tooltip::text(task))
                    .child(Icon::from_path(icon).size(IconSize::Small))
                    .on_click(spawn_platformio_task(task)),
            );
        }
        controls
            .child(
                Button::new("platformio-environment", environment)
                    .size(ButtonSize::Compact)
                    .label_size(LabelSize::Small)
                    .start_icon(Icon::new(IconName::Folder).size(IconSize::Small))
                    .tooltip(Tooltip::text("PlatformIO: Select environment"))
                    .on_click(spawn_platformio_task("PlatformIO: Select environment")),
            )
            .child(
                Button::new("platformio-port", port)
                    .size(ButtonSize::Compact)
                    .label_size(LabelSize::Small)
                    .start_icon(Icon::from_path("icons/pio_plug.svg").size(IconSize::Small))
                    .tooltip(Tooltip::text("PlatformIO: Select port"))
                    .on_click(spawn_platformio_task("PlatformIO: Select port")),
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
