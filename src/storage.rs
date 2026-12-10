//! Per-user preferences and local workspace state.

use crate::{git::history::HistoryFilter, release_notifications::ReleaseVersion};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    #[default]
    #[serde(rename = "system")]
    System,
    #[serde(rename = "zh-CN")]
    Chinese,
    #[serde(rename = "en")]
    English,
}

impl Language {
    pub fn resolve(self, system: Option<&str>) -> &'static str {
        match self {
            Self::Chinese => "zh-CN",
            Self::English => "en",
            Self::System => {
                let tag = system
                    .unwrap_or_default()
                    .split(['.', '@'])
                    .next()
                    .unwrap_or_default();
                let tag = tag.replace('_', "-").to_ascii_lowercase();
                let mut subtags = tag.split('-');
                if subtags.next() == Some("zh")
                    && matches!(subtags.next(), None | Some("hans" | "cn" | "sg" | "my"))
                {
                    "zh-CN"
                } else {
                    "en"
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProjectWindow {
    #[default]
    Ask,
    Current,
    New,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePalette {
    Celadon,
    Dusk,
    Sand,
    MistBlue,
    Moss,
    Rose,
    Ink,
    #[default]
    #[serde(other)]
    Classic,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AppSettings {
    pub language_preference: Language,
    pub appearance: Appearance,
    pub theme_palette: ThemePalette,
    pub project_window: ProjectWindow,
    pub preview_wrap: bool,
    pub ssh_identity: Option<OsString>,
    pub session: SessionSettings,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            language_preference: Language::default(),
            appearance: Appearance::default(),
            theme_palette: ThemePalette::default(),
            project_window: ProjectWindow::default(),
            preview_wrap: true,
            ssh_identity: None,
            session: SessionSettings::default(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionSettings {
    pub projects: Vec<SessionProject>,
    pub active_project: Option<OsString>,
    pub layout: SessionLayout,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionProject {
    pub path: OsString,
    pub recursive: bool,
    pub pinned_worktrees: Vec<OsString>,
    pub active_worktree: Option<OsString>,
    pub entry: SessionEntry,
    pub filters: Vec<SessionFilter>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SessionEntry {
    Changes,
    #[default]
    History,
    Dashboard,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionFilter {
    /// No worktree identifies the project-wide filter.
    pub worktree: Option<OsString>,
    pub filter: HistoryFilter,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionLayout {
    pub graph_at_bottom: bool,
    pub changes: Option<f32>,
    pub stacked_changes: Option<f32>,
    pub references: Option<f32>,
    pub graph: Option<f32>,
}

impl AppSettings {
    pub(crate) fn path() -> io::Result<PathBuf> {
        Ok(dirs::data_dir()
            .ok_or_else(|| io::Error::other("User data directory unavailable"))?
            .join("patchfolio")
            .join("settings.json"))
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        load_json(path)
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        save_json(self, path)
    }
}

pub(crate) fn dismissed_release() -> io::Result<Option<ReleaseVersion>> {
    load_dismissed_release(&release_notifications_path()?)
}

pub(crate) fn dismiss_release(version: &ReleaseVersion) -> io::Result<()> {
    save_dismissed_release(&release_notifications_path()?, version)
}

fn release_notifications_path() -> io::Result<PathBuf> {
    Ok(AppSettings::path()?.with_file_name("release-notifications.json"))
}

fn load_dismissed_release(path: &Path) -> io::Result<Option<ReleaseVersion>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let record: serde_json::Value = serde_json::from_slice(&bytes)?;
    let version = record
        .get("highestDismissedVersion")
        .and_then(serde_json::Value::as_str)
        .and_then(ReleaseVersion::parse)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid dismissed version"))?;
    Ok(Some(version))
}

fn save_dismissed_release(path: &Path, version: &ReleaseVersion) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Invalid storage path"))?;
    fs::create_dir_all(parent)?;
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    if load_dismissed_release(path)?
        .as_ref()
        .is_none_or(|previous| previous < version)
    {
        save_json(
            &serde_json::json!({ "highestDismissedVersion": version.as_str() }),
            path,
        )?;
    }
    Ok(())
}

#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct RecentFolders(Vec<RecentFolder>);

// OsString preserves platform-native paths that don't round-trip through UTF-8.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum RecentFolder {
    Repository(OsString),
    Workspace(OsString),
}

impl RecentFolder {
    pub(crate) fn path(&self) -> &Path {
        match self {
            Self::Repository(path) | Self::Workspace(path) => Path::new(path),
        }
    }
}

impl RecentFolders {
    pub(crate) fn path() -> io::Result<PathBuf> {
        Ok(AppSettings::path()?.with_file_name("recent-folders.json"))
    }

    pub(crate) fn load(path: &Path) -> io::Result<Self> {
        load_json(path)
    }

    pub(crate) fn save(&self, path: &Path) -> io::Result<()> {
        save_json(self, path)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &RecentFolder> {
        self.0.iter()
    }

    pub(crate) fn remember(&mut self, folder: RecentFolder) -> bool {
        if self.0.first() == Some(&folder) {
            return false;
        }
        self.0.retain(|previous| previous.path() != folder.path());
        self.0.insert(0, folder);
        true
    }

    pub(crate) fn forget(&mut self, project: &Path, storage: &Path) -> io::Result<()> {
        let Some(index) = self.0.iter().position(|folder| folder.path() == project) else {
            return Ok(());
        };
        let folder = self.0.remove(index);
        if let Err(error) = self.save(storage) {
            self.0.insert(index, folder);
            return Err(error);
        }
        Ok(())
    }
}

fn load_json<T: DeserializeOwned + Default>(path: &Path) -> io::Result<T> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error),
    }
}

fn save_json(value: &impl Serialize, path: &Path) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Invalid storage path"))?;
    fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(temporary.as_file_mut(), value)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeList {
    pub name: String,
    pub paths: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shelf {
    pub id: String,
    pub name: String,
    pub paths: Vec<PathBuf>,
    pub created_at: u64,
}

#[derive(Serialize, Deserialize)]
struct StoredList {
    owner: OsString,
    name: String,
    paths: Vec<OsString>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct StoredShelf {
    pub repository: OsString,
    pub name: String,
    pub paths: Vec<OsString>,
    pub created_at: u64,
    pub base: String,
    pub staged: String,
    pub worktree: String,
    pub untracked: String,
}

#[derive(Clone)]
pub(crate) struct SavedStore {
    directory: PathBuf,
}

impl SavedStore {
    pub(crate) fn standard() -> io::Result<Self> {
        Ok(Self::new(
            &AppSettings::path()?.with_file_name("saved-changes"),
        ))
    }

    pub(crate) fn new(directory: &Path) -> Self {
        Self {
            directory: directory.to_owned(),
        }
    }

    pub(crate) fn lists(&self, owner: &Path) -> io::Result<Vec<ChangeList>> {
        let records: Vec<StoredList> = load_json(&self.directory.join("lists.json"))?;
        Ok(records
            .into_iter()
            .filter(|list| list.owner == owner.as_os_str())
            .map(|list| ChangeList {
                name: list.name,
                paths: list.paths.into_iter().map(PathBuf::from).collect(),
            })
            .collect())
    }

    pub(crate) fn save_list(
        &self,
        owner: &Path,
        name: &str,
        paths: Option<&[PathBuf]>,
        expected: &[ChangeList],
    ) -> io::Result<bool> {
        fs::create_dir_all(&self.directory)?;
        // Serialize read-modify-write across worktrees and application instances.
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.directory.join("lists.lock"))?;
        lock.try_lock()?;
        if self.lists(owner)? != expected {
            return Ok(false);
        }
        let index = self.directory.join("lists.json");
        let mut lists: Vec<StoredList> = load_json(&index)?;
        lists.retain(|list| list.owner != owner.as_os_str() || list.name != name);
        if let Some(paths) = paths {
            lists.push(StoredList {
                owner: owner.as_os_str().to_owned(),
                name: name.to_owned(),
                paths: paths
                    .iter()
                    .map(|path| path.as_os_str().to_owned())
                    .collect(),
            });
            lists.sort_by(|a, b| (&a.owner, &a.name).cmp(&(&b.owner, &b.name)));
        }
        save_json(&lists, &index)?;
        drop(lock);
        Ok(true)
    }

    pub(crate) fn shelves(&self, repository: &Path) -> io::Result<Vec<Shelf>> {
        let entries = match fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut shelves = Vec::new();
        for entry in entries {
            let entry = entry?;
            let filename = entry.file_name();
            let Some(id) = filename
                .to_str()
                .and_then(|name| name.strip_prefix("shelf-"))
            else {
                continue;
            };
            if !valid_shelf_id(id) || !entry.file_type()?.is_file() {
                continue;
            }
            let (shelf, _) = self.open_shelf(id)?;
            if shelf.repository == repository.as_os_str() {
                shelves.push(Shelf {
                    id: id.to_owned(),
                    name: shelf.name,
                    paths: shelf.paths.into_iter().map(PathBuf::from).collect(),
                    created_at: shelf.created_at,
                });
            }
        }
        shelves.sort_by(|a, b| (&b.created_at, &b.id).cmp(&(&a.created_at, &a.id)));
        Ok(shelves)
    }

    pub(crate) fn open_shelf(&self, id: &str) -> io::Result<(StoredShelf, impl io::Read)> {
        use io::BufRead;

        if !valid_shelf_id(id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid shelf ID",
            ));
        }
        let file = fs::File::open(self.directory.join(format!("shelf-{id}")))?;
        let mut input = io::BufReader::new(file);
        let mut header = Vec::new();
        input.read_until(b'\n', &mut header)?;
        let shelf = serde_json::from_slice(&header)?;
        Ok((shelf, input))
    }

    pub(crate) fn save_shelf(&self, shelf: &StoredShelf, pack: &[u8]) -> io::Result<()> {
        use io::Write;

        #[cfg(unix)]
        let unsynced_parents = self
            .directory
            .ancestors()
            .skip(1)
            .take_while(|parent| !parent.is_dir())
            .count()
            + 1;
        fs::create_dir_all(&self.directory)?;
        let mut output = tempfile::Builder::new()
            .prefix(".shelf-")
            .tempfile_in(&self.directory)?;
        let name = output
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix('.'))
            .ok_or_else(|| io::Error::other("could not name the shelf"))?;
        let destination = self.directory.join(name);
        serde_json::to_writer(output.as_file_mut(), shelf)?;
        output.write_all(b"\n")?;
        output.write_all(pack)?;
        output.as_file().sync_all()?;
        output.persist_noclobber(destination)?;
        #[cfg(unix)]
        for directory in self.directory.ancestors().take(unsynced_parents + 1) {
            fs::File::open(directory)?.sync_all()?;
        }
        Ok(())
    }
}

fn valid_shelf_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

#[cfg(test)]
mod release_notifications {
    use super::*;
    use std::{sync::Barrier, thread};

    #[test]
    fn dismissal_is_independent_of_older_app_settings() {
        let directory = tempfile::tempdir().unwrap();
        let settings_path = directory.path().join("settings.json");
        let settings = serde_json::to_vec(&serde_json::json!({
            "appearance": "dark",
            "session": { "activeProject": OsString::from("project") }
        }))
        .unwrap();
        fs::write(&settings_path, &settings).unwrap();
        let storage_path = settings_path.with_file_name("release-notifications.json");
        let version = ReleaseVersion::parse("0.1.10").unwrap();

        assert_eq!(load_dismissed_release(&storage_path).unwrap(), None);
        save_dismissed_release(&storage_path, &version).unwrap();
        for _ in 0..2 {
            assert_eq!(
                load_dismissed_release(&storage_path).unwrap().as_ref(),
                Some(&version)
            );
        }
        assert_eq!(
            fs::read(&storage_path).unwrap(),
            br#"{"highestDismissedVersion":"0.1.10"}"#
        );
        assert_eq!(fs::read(&settings_path).unwrap(), settings);
        let settings = AppSettings::load(&settings_path).unwrap();
        assert_eq!(settings.appearance, Appearance::Dark);
        assert_eq!(settings.session.active_project, Some("project".into()));
    }

    #[test]
    fn concurrent_dismissals_keep_the_highest_version() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("release-notifications.json");
        let start = Barrier::new(2);
        let older = ReleaseVersion::parse("0.1.9").unwrap();
        let newer = ReleaseVersion::parse("0.1.10").unwrap();

        thread::scope(|scope| {
            for version in [&older, &newer] {
                let (start, path) = (&start, &path);
                scope.spawn(move || {
                    start.wait();
                    save_dismissed_release(path, version).unwrap();
                });
            }
        });
        save_dismissed_release(&path, &older).unwrap();
        assert_eq!(load_dismissed_release(&path).unwrap(), Some(newer));
    }

    #[test]
    fn invalid_records_and_lock_errors_preserve_existing_data() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("release-notifications.json");
        let version = ReleaseVersion::parse("0.1.11").unwrap();
        let invalid_records: &[&[u8]] = &[
            b"{",
            b"{}",
            br#"["0.1.10"]"#,
            br#"{"highestDismissedVersion": null}"#,
            br#"{"highestDismissedVersion": "v0.1.10"}"#,
            br#"{"highestDismissedVersion": "0.1.010"}"#,
        ];
        for record in invalid_records {
            fs::write(&path, record).unwrap();
            assert!(load_dismissed_release(&path).is_err());
            assert!(save_dismissed_release(&path, &version).is_err());
            assert_eq!(fs::read(&path).unwrap(), *record);
        }

        let valid_record = br#"{"highestDismissedVersion":"0.1.10"}"#;
        fs::write(&path, valid_record).unwrap();
        let lock_path = path.with_extension("lock");
        fs::remove_file(&lock_path).unwrap();
        fs::create_dir(&lock_path).unwrap();
        assert!(save_dismissed_release(&path, &version).is_err());
        assert_eq!(fs::read(&path).unwrap(), valid_record);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_folders_keep_distinct_paths_in_opening_order_across_launches() {
        let directory = tempfile::tempdir().unwrap();
        let storage = directory.path().join("recent-folders.json");
        let first = directory.path().join("work").join("repo");
        let second = directory.path().join("personal").join("repo");
        let mut recent = RecentFolders::load(&storage).unwrap();
        let repository = RecentFolder::Repository(first.clone().into_os_string());
        let second_folder = RecentFolder::Workspace(second.clone().into_os_string());
        let first_folder = RecentFolder::Workspace(first.clone().into_os_string());
        assert!(recent.iter().next().is_none());
        assert!(recent.remember(repository));
        assert!(recent.remember(second_folder));
        assert!(recent.remember(first_folder.clone()));
        assert!(!recent.remember(first_folder));
        recent.save(&storage).unwrap();
        let restored = RecentFolders::load(&storage).unwrap();
        assert_eq!(
            restored.iter().map(RecentFolder::path).collect::<Vec<_>>(),
            [first.as_path(), second.as_path()]
        );
        assert!(matches!(
            restored.iter().next(),
            Some(RecentFolder::Workspace(_))
        ));
    }

    #[test]
    fn forgetting_a_project_updates_only_its_record_and_rolls_back_on_error() {
        let directory = tempfile::tempdir().unwrap();
        let storage = directory.path().join("recent-folders.json");
        let keep = directory.path().join("work/repo");
        let remove = directory.path().join("personal/repo");
        fs::create_dir_all(&remove).unwrap();
        let mut recent = RecentFolders::default();
        recent.remember(RecentFolder::Repository(keep.clone().into_os_string()));
        recent.remember(RecentFolder::Workspace(remove.clone().into_os_string()));
        recent.save(&storage).unwrap();

        assert!(recent.forget(&remove, &storage.join("blocked")).is_err());
        assert_eq!(
            recent.iter().next().map(RecentFolder::path),
            Some(remove.as_path())
        );
        recent.forget(&remove, &storage).unwrap();
        let restored = RecentFolders::load(&storage).unwrap();
        assert_eq!(
            restored.iter().map(RecentFolder::path).collect::<Vec<_>>(),
            [keep.as_path()]
        );
        assert!(remove.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn recent_folders_restore_non_utf8_paths() {
        use std::os::unix::ffi::OsStringExt;

        let directory = tempfile::tempdir().unwrap();
        let storage = directory.path().join("recent-folders.json");
        let path = directory
            .path()
            .join(OsString::from_vec(b"repo-\xff".to_vec()));
        let mut recent = RecentFolders::default();
        recent.remember(RecentFolder::Repository(path.clone().into_os_string()));
        recent.save(&storage).unwrap();
        let restored = RecentFolders::load(&storage).unwrap();
        assert_eq!(
            restored.iter().next().map(RecentFolder::path),
            Some(path.as_path())
        );
    }
}
