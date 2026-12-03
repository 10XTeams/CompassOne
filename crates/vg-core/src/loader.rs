//! 🧩 Loader: scans the folders added in settings and loads their skills / Agents / plugins / MCP servers into the current project.
//!
//! Scanning only asks what a folder "contains", not what it "is": plugins by `.claude-plugin/`, skills by folders with a `SKILL.md`,
//! Agents by `.md` files with front matter -- at the folder's top level or under its `skills/` / `agents/`.
//! The only either-or is plugins: **a folder that declares a plugin contributes only that plugin**; the skills and Agents inside belong to the plugin and load with it,
//! and listing them again separately would only invite duplicate loading. MCP servers come from `.mcp.json` (or `mcp.json`) at the folder root, likewise listed only for non-plugin folders.
//!
//! On apply the two kinds of things go to two places: skills and Agents are copied into the project's `.claude/`; plugins are toggled in the project's
//! `.claude/settings.local.json` (`.local` because registering a plugin folder needs an absolute path, which is a fact about this machine,
//! not the repo); MCP servers are written into `.mcp.json` at the project root (Claude Code's project-level MCP config),
//! and also approved in `enabledMcpjsonServers` in `settings.local.json`, so there's no prompt on every launch.
//!
//! A name can only be loaded once (there is only one `.claude/skills/<name>`, and only one key in `enabledPlugins`),
//! so the first folder providing a name owns it; later items with the same name show as "duplicate" and are disabled, rather than silently picking one.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::i18n::{t, Bilingual};
use crate::paths::home_dir;
use crate::tr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Skill,
    Agent,
    Plugin,
    Mcp,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Skill, Kind::Agent, Kind::Plugin, Kind::Mcp];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Skill => "skill",
            Kind::Agent => "agent",
            Kind::Plugin => "plugin",
            Kind::Mcp => "mcp",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Skill => t("技能", "Skills"),
            Kind::Agent => "Agent",
            Kind::Plugin => t("插件", "Plugins"),
            Kind::Mcp => "MCP",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginEntry {
    pub name: String,
    /// Owning marketplace; empty for a single-plugin folder without marketplace.json
    pub marketplace: String,
    pub description: String,
    pub library_dir: PathBuf,
}

impl PluginEntry {
    /// The id Claude Code uses in `enabledPlugins`
    pub fn id(&self) -> String {
        if self.marketplace.is_empty() {
            self.name.clone()
        } else {
            format!("{}@{}", self.name, self.marketplace)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillEntry {
    pub name: String,
    /// Source folder (not necessarily `<library>/<name>`; may be under `skills/`)
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentEntry {
    pub file_name: String,
    pub path: PathBuf,
}

impl AgentEntry {
    pub fn name(&self) -> String {
        self.file_name.strip_suffix(".md").unwrap_or(&self.file_name).to_string()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct McpEntry {
    pub name: String,
    /// This entry's config from `mcpServers` verbatim, written into the project as-is on apply
    pub config: Value,
    /// The manifest file that provides it
    pub path: PathBuf,
}

impl McpEntry {
    /// One-line description: the command line for local commands, the address for remote services
    pub fn summary(&self) -> String {
        if let Some(url) = self.config.get("url").and_then(Value::as_str) {
            return url.to_string();
        }
        let mut parts: Vec<String> = self.config.get("command").and_then(Value::as_str).map(str::to_string).into_iter().collect();
        if let Some(args) = self.config.get("args").and_then(Value::as_array) {
            parts.extend(args.iter().filter_map(Value::as_str).map(str::to_string));
        }
        if parts.is_empty() { tilde(&self.path) } else { parts.join(" ") }
    }
}

/// File names in a library folder treated as MCP manifests, earlier ones take precedence
pub const MCP_FILES: &[&str] = &[".mcp.json", "mcp.json"];

#[derive(Debug, Clone, PartialEq)]
pub struct Scan {
    pub dir: PathBuf,
    /// Name declared in `marketplace.json`; only a named marketplace can be registered in project settings
    pub marketplace: Option<String>,
    pub plugins: Vec<PluginEntry>,
    pub skills: Vec<SkillEntry>,
    pub agents: Vec<AgentEntry>,
    pub mcp_servers: Vec<McpEntry>,
}

/// Scans all folders that still exist, keeping the order they were added in
pub fn scan_all(dirs: &[PathBuf]) -> Vec<Scan> {
    dirs.iter().filter(|d| d.is_dir()).map(|d| scan(d)).collect()
}

pub fn scan(dir: &Path) -> Scan {
    let (marketplace, plugins) = read_plugins(dir);
    // Go by the manifest, not the plugin count: a marketplace listing zero plugins is still a plugin folder, and its plugin sources must not be listed as skills
    if marketplace.is_some() || !plugins.is_empty() {
        return Scan { dir: dir.to_path_buf(), marketplace, plugins, skills: vec![], agents: vec![], mcp_servers: vec![] };
    }
    Scan {
        dir: dir.to_path_buf(),
        marketplace: None,
        plugins: vec![],
        skills: read_skills(dir),
        agents: read_agents(dir),
        mcp_servers: read_mcp_servers(dir),
    }
}

/// MCP servers = each entry of `mcpServers` in the manifest at the folder root. A broken manifest counts as none and doesn't affect anything else
fn read_mcp_servers(dir: &Path) -> Vec<McpEntry> {
    let mut found: Vec<McpEntry> = vec![];
    for file in MCP_FILES {
        let path = dir.join(file);
        let Some(servers) = read_object(&path).and_then(|o| o.get("mcpServers").and_then(Value::as_object).cloned()) else { continue };
        for (name, config) in servers {
            if config.is_object() && !found.iter().any(|m| m.name == name) {
                found.push(McpEntry { name, config, path: path.clone() });
            }
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

fn file_stem_name(dir: &Path) -> String {
    dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// A marketplace has `.claude-plugin/marketplace.json`, a single plugin has `.claude-plugin/plugin.json`
fn read_plugins(dir: &Path) -> (Option<String>, Vec<PluginEntry>) {
    let manifest = dir.join(".claude-plugin");
    if let Some(obj) = read_object(&manifest.join("marketplace.json")) {
        // A marketplace whose name can't be read is still a marketplace; use the folder name
        let name = obj.get("name").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| file_stem_name(dir));
        let plugins = obj
            .get("plugins")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|p| {
                        let plugin_name = p.get("name").and_then(Value::as_str).filter(|n| !n.is_empty())?;
                        Some(PluginEntry {
                            name: plugin_name.to_string(),
                            marketplace: name.clone(),
                            description: p.get("description").and_then(Value::as_str).unwrap_or("").to_string(),
                            library_dir: dir.to_path_buf(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        return (Some(name), plugins);
    }
    if let Some(obj) = read_object(&manifest.join("plugin.json")) {
        let name = obj.get("name").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| file_stem_name(dir));
        return (
            None,
            vec![PluginEntry {
                name,
                marketplace: String::new(),
                description: obj.get("description").and_then(Value::as_str).unwrap_or("").to_string(),
                library_dir: dir.to_path_buf(),
            }],
        );
    }
    (None, vec![])
}

/// Skill = a folder with `SKILL.md`, under `skills/` or at the top level.
/// Legacy library compatibility: if there's no `SKILL.md` anywhere, every subfolder counts as a skill.
fn read_skills(dir: &Path) -> Vec<SkillEntry> {
    let mut found = vec![];
    let mut seen = HashSet::new();
    for root in [dir.join("skills"), dir.to_path_buf()] {
        for name in subfolders(&root) {
            let path = root.join(&name);
            if path.join("SKILL.md").exists() && seen.insert(name.clone()) {
                found.push(SkillEntry { name, path });
            }
        }
    }
    if !found.is_empty() {
        return found;
    }
    subfolders(dir).into_iter().map(|name| SkillEntry { path: dir.join(&name), name }).collect()
}

/// Only needed for the legacy fallback: the folder's own docs, not Agents
const DOC_FILES: &[&str] = &["readme.md", "license.md", "changelog.md", "contributing.md", "claude.md", "agents.md"];

/// Agent = an `.md` that starts with YAML front matter, under `agents/` or at the top level.
/// Legacy library compatibility: if there's no front matter anywhere, every top-level `.md` except docs counts
fn read_agents(dir: &Path) -> Vec<AgentEntry> {
    let mut found = vec![];
    let mut seen = HashSet::new();
    for root in [dir.join("agents"), dir.to_path_buf()] {
        for name in markdown_files(&root) {
            let path = root.join(&name);
            if has_front_matter(&path) && seen.insert(name.clone()) {
                found.push(AgentEntry { file_name: name, path });
            }
        }
    }
    if !found.is_empty() {
        return found;
    }
    markdown_files(dir)
        .into_iter()
        .filter(|n| !DOC_FILES.contains(&n.to_lowercase().as_str()))
        .map(|name| AgentEntry { path: dir.join(&name), file_name: name })
        .collect()
}

/// Non-hidden subfolder names at the top level, sorted
pub fn subfolders(dir: &Path) -> Vec<String> {
    list(dir, |p| p.is_dir(), |_| true)
}

/// Non-hidden `.md` file names at the top level, sorted
pub fn markdown_files(dir: &Path) -> Vec<String> {
    list(dir, |p| p.is_file(), |n| n.to_lowercase().ends_with(".md"))
}

fn list(dir: &Path, kind: impl Fn(&Path) -> bool, name_ok: impl Fn(&str) -> bool) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (!name.starts_with('.') && name_ok(&name) && kind(&e.path())).then_some(name)
        })
        .collect();
    names.sort();
    names
}

/// Whether the file starts (skipping blank lines) with `---`. Reads only the first 512 bytes: no front matter in the first few lines means none
fn has_front_matter(path: &Path) -> bool {
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let mut buf = vec![0u8; 512];
    let Ok(n) = f.read(&mut buf) else { return false };
    let head = String::from_utf8_lossy(&buf[..n]);
    head.lines().map(str::trim).find(|l| !l.is_empty()) == Some("---")
}

/// Missing or broken manifests return None -- a broken manifest only means "no plugin here"; the folder's skills and Agents can still load
fn read_object(path: &Path) -> Option<Map<String, Value>> {
    let text = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str(&text).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

// MARK: - Project plugin settings (only reads/writes the two keys enabledPlugins and extraKnownMarketplaces)

/// Parses a JSON object file. Missing or empty -> empty object; malformed -> error, so one write doesn't flatten a hand-edited settings file that has a mistake
fn read_settings(path: &Path) -> Result<Map<String, Value>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(e.to_string()),
    };
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str(&text) {
        Ok(Value::Object(map)) => Ok(map),
        _ => {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            Err(tr!("{name} 不是合法的 JSON", "{name} isn't valid JSON"))
        }
    }
}

/// Plugin ids enabled in the settings file. A missing file or key is an empty set, not an error
pub fn enabled_plugin_ids(path: &Path) -> Result<BTreeSet<String>, String> {
    let root = read_settings(path)?;
    Ok(root
        .get("enabledPlugins")
        .and_then(Value::as_object)
        .map(|m| m.iter().filter(|(_, v)| v.as_bool() == Some(true)).map(|(k, _)| k.clone()).collect())
        .unwrap_or_default())
}

/// Rewrites `enabledPlugins` to exactly `enabled`, and maintains the part of `extraKnownMarketplaces` this panel owns;
/// all other settings in the file are preserved. Marketplaces with no plugins enabled any more are unregistered, so paths don't pile up in the file.
pub fn write_plugin_settings(
    path: &Path,
    enabled: &BTreeSet<String>,
    managed_marketplaces: &[(String, PathBuf)],
) -> Result<(), String> {
    let existed = path.exists();
    let mut root = read_settings(path)?;

    if enabled.is_empty() {
        root.remove("enabledPlugins");
    } else {
        root.insert("enabledPlugins".into(), enabled.iter().map(|id| (id.clone(), Value::Bool(true))).collect::<Map<_, _>>().into());
    }

    let mut markets = root.get("extraKnownMarketplaces").and_then(Value::as_object).cloned().unwrap_or_default();
    for (name, dir) in managed_marketplaces {
        let still_enabled = enabled.iter().any(|id| id.ends_with(&format!("@{name}")));
        let dir_str = dir.to_string_lossy();
        if still_enabled {
            markets.insert(name.clone(), json!({"source": {"source": "directory", "path": dir_str}}));
        } else if markets.get(name).and_then(|m| m.pointer("/source/path")).and_then(Value::as_str) == Some(&dir_str) {
            markets.remove(name); // We added it, and it's no longer needed
        }
    }
    if markets.is_empty() {
        root.remove("extraKnownMarketplaces");
    } else {
        root.insert("extraKnownMarketplaces".into(), Value::Object(markets));
    }

    write_json(path, root, existed)
}

/// Writes back a JSON object file. Doesn't write if the file didn't exist and would be an empty object -- just browsing the panel must never leave empty files in the project
fn write_json(path: &Path, root: Map<String, Value>, existed: bool) -> Result<(), String> {
    if root.is_empty() && !existed {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(&Value::Object(root)).map_err(|e| e.to_string())?;
    // Write a temp file then rename: crashing halfway won't leave corrupted settings
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text + "\n").map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

// MARK: - Project MCP config (mcpServers in `.mcp.json` + the approval list in settings.local.json)

/// Server names already in the project's `.mcp.json`. A missing file or key is an empty set
pub fn project_mcp_names(path: &Path) -> Result<BTreeSet<String>, String> {
    let root = read_settings(path)?;
    Ok(root.get("mcpServers").and_then(Value::as_object).map(|m| m.keys().cloned().collect()).unwrap_or_default())
}

/// Adds `add` to mcpServers in `.mcp.json` (existing names are not overwritten) and removes `remove`; everything else in the file is preserved.
/// Returns the names actually added
pub fn write_mcp_servers(path: &Path, add: &[(String, Value)], remove: &[String]) -> Result<Vec<String>, String> {
    let existed = path.exists();
    let mut root = read_settings(path)?;
    let mut servers = root.get("mcpServers").and_then(Value::as_object).cloned().unwrap_or_default();
    let mut added = vec![];
    for (name, config) in add {
        if !servers.contains_key(name) {
            servers.insert(name.clone(), config.clone());
            added.push(name.clone());
        }
    }
    for name in remove {
        servers.remove(name);
    }
    if servers.is_empty() {
        root.remove("mcpServers");
    } else {
        root.insert("mcpServers".into(), Value::Object(servers));
    }
    if root.is_empty() && existed {
        // Only an empty shell left: this file existed only for these servers
        std::fs::remove_file(path).map_err(|e| e.to_string())?;
        return Ok(added);
    }
    write_json(path, root, existed)?;
    Ok(added)
}

/// Approves / revokes the project's `.mcp.json` servers in the settings file: adds `approve` to `enabledMcpjsonServers` and removes `revoke`;
/// approving also removes them from `disabledMcpjsonServers` (otherwise they'd still be rejected). All other settings are preserved
pub fn write_mcp_approvals(path: &Path, approve: &[String], revoke: &[String]) -> Result<(), String> {
    let existed = path.exists();
    let mut root = read_settings(path)?;
    let edit = |root: &mut Map<String, Value>, key: &str, add: &[String], drop: &[String]| {
        let mut names: Vec<String> = root
            .get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        names.retain(|n| !drop.contains(n));
        for n in add {
            if !names.contains(n) {
                names.push(n.clone());
            }
        }
        if names.is_empty() {
            root.remove(key);
        } else {
            root.insert(key.into(), names.into_iter().map(Value::String).collect::<Vec<_>>().into());
        }
    };
    edit(&mut root, "enabledMcpjsonServers", approve, revoke);
    if root.contains_key("disabledMcpjsonServers") {
        edit(&mut root, "disabledMcpjsonServers", &[], approve);
    }
    write_json(path, root, existed)
}

// MARK: - Panel model

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocker {
    /// Another added folder already provides this name
    Duplicate(PathBuf),
    /// A bare plugin folder declares no marketplace, so project settings can't reference it
    NoMarketplace,
}

#[derive(Debug, Clone)]
pub struct LoaderItem {
    pub kind: Kind,
    /// Name when installed: skill folder name, `<agent>.md`, `name@marketplace`, or MCP server name
    pub key: String,
    pub name: String,
    /// Source folder; None = already in the project but not provided by any added folder
    pub source_dir: Option<PathBuf>,
    pub source_path: Option<PathBuf>,
    /// Config to write into the project for an MCP server
    pub mcp_config: Option<Value>,
    pub detail: String,
    pub blocker: Option<Blocker>,
    /// Already loaded when the panel was opened
    pub loaded: bool,
    pub checked: bool,
}

pub const ORPHAN_NOTE: Bilingual = Bilingual::new(
    "项目里有,但没有任何已添加的文件夹提供它 —— 取消勾选即永久移除",
    "In the project, but none of the added folders provide it. Unchecking removes it for good",
);

/// The first folder owns a name; all later ones are duplicates
#[derive(Default)]
struct Ownership(HashMap<(Kind, String), PathBuf>);

impl Ownership {
    fn claim(&mut self, kind: Kind, key: &str, dir: &Path) -> Option<PathBuf> {
        match self.0.get(&(kind, key.to_string())) {
            Some(owner) => Some(owner.clone()),
            None => {
                self.0.insert((kind, key.to_string()), dir.to_path_buf());
                None
            }
        }
    }

    fn is_claimed(&self, kind: Kind, key: &str) -> bool {
        self.0.contains_key(&(kind, key.to_string()))
    }
}

#[derive(Debug, Default)]
pub struct ApplyOutcome {
    pub copied: usize,
    pub removed: usize,
    pub switched_on: usize,
    pub switched_off: usize,
    pub mcp_added: usize,
    pub mcp_removed: usize,
    pub failures: Vec<String>,
    /// Reload commands the running claude needs to execute (one for skills/Agents and one for plugins, not overwriting each other)
    pub reloads: Vec<&'static str>,
}

impl ApplyOutcome {
    pub fn summary(&self) -> String {
        let mut parts = vec![];
        if self.copied + self.removed > 0 {
            parts.push(tr!("复制 {},删除 {}", "{} copied, {} removed", self.copied, self.removed));
        }
        if self.switched_on + self.switched_off > 0 {
            parts.push(tr!("插件启用 {},停用 {}", "{} plugins enabled, {} disabled", self.switched_on, self.switched_off));
        }
        if self.mcp_added + self.mcp_removed > 0 {
            parts.push(tr!(
                "MCP 加入 {},移除 {}(重启 claude 后生效)",
                "{} MCP servers added, {} removed (takes effect after restarting claude)",
                self.mcp_added,
                self.mcp_removed
            ));
        }
        if !self.failures.is_empty() {
            return tr!("部分失败 —— {}", "Some changes failed: {}", self.failures.join("; "));
        }
        if parts.is_empty() { t("没有变化", "No changes").into() } else { tr!("已同步:{}", "Synced: {}", parts.join(" · ")) }
    }
}

pub struct LoaderState {
    pub project: PathBuf,
    pub scans: Vec<Scan>,
    pub items: Vec<LoaderItem>,
    /// Missing folders, unreadable settings files ... only warn, don't block
    pub warning: Option<String>,
}

impl LoaderState {
    pub fn settings_path(&self) -> PathBuf {
        self.project.join(".claude").join("settings.local.json")
    }

    pub fn mcp_path(&self) -> PathBuf {
        self.project.join(".mcp.json")
    }

    pub fn target_dir(&self, kind: Kind) -> Option<PathBuf> {
        match kind {
            Kind::Skill => Some(self.project.join(".claude").join("skills")),
            Kind::Agent => Some(self.project.join(".claude").join("agents")),
            Kind::Plugin | Kind::Mcp => None,
        }
    }

    pub fn has_changes(&self) -> bool {
        self.items.iter().any(|i| i.checked != i.loaded)
    }

    /// The folder's own name; the full path when it shares a name with another added folder
    pub fn folder_title(&self, dir: &Path) -> String {
        folder_title(&self.scans, dir)
    }

    pub fn load(project: &Path, library_dirs: &[PathBuf]) -> LoaderState {
        let scans = scan_all(library_dirs);
        let mut warnings = vec![];
        let missing: Vec<String> = library_dirs.iter().filter(|d| !d.is_dir()).map(|d| tilde(d)).collect();
        if !missing.is_empty() {
            warnings.push(tr!("文件夹不存在:{}", "Folder not found: {}", missing.join(", ")));
        }
        let mut state = LoaderState { project: project.to_path_buf(), scans, items: vec![], warning: None };

        let enabled = match enabled_plugin_ids(&state.settings_path()) {
            Ok(ids) => ids,
            Err(e) => {
                warnings.push(tr!("无法读取设置:{e}", "Couldn't read settings: {e}"));
                BTreeSet::new()
            }
        };
        let loaded_skills: BTreeSet<String> =
            state.target_dir(Kind::Skill).map(|d| subfolders(&d)).unwrap_or_default().into_iter().collect();
        let loaded_agents: BTreeSet<String> =
            state.target_dir(Kind::Agent).map(|d| markdown_files(&d)).unwrap_or_default().into_iter().collect();
        let loaded_mcp = match project_mcp_names(&state.mcp_path()) {
            Ok(names) => names,
            Err(e) => {
                warnings.push(tr!("无法读取 MCP 配置:{e}", "Couldn't read the MCP config: {e}"));
                BTreeSet::new()
            }
        };

        let mut items = vec![];
        let mut owners = Ownership::default();
        let dup = |owner: PathBuf| Blocker::Duplicate(owner);

        for scan in &state.scans {
            for plugin in &scan.plugins {
                let blocker = match owners.claim(Kind::Plugin, &plugin.name, &scan.dir) {
                    Some(owner) => Some(dup(owner)),
                    None if plugin.marketplace.is_empty() => Some(Blocker::NoMarketplace),
                    None => None,
                };
                let loaded = blocker.is_none() && enabled.contains(&plugin.id());
                let fallback = if plugin.description.is_empty() { plugin.id() } else { plugin.description.clone() };
                items.push(LoaderItem {
                    kind: Kind::Plugin,
                    key: plugin.id(),
                    name: plugin.name.clone(),
                    source_dir: Some(scan.dir.clone()),
                    source_path: None,
                    mcp_config: None,
                    detail: blocker_detail(&state.scans, blocker.as_ref()).unwrap_or(fallback),
                    blocker,
                    loaded,
                    checked: loaded,
                });
            }
            for skill in &scan.skills {
                let blocker = owners.claim(Kind::Skill, &skill.name, &scan.dir).map(dup);
                let loaded = blocker.is_none() && loaded_skills.contains(&skill.name);
                items.push(LoaderItem {
                    kind: Kind::Skill,
                    key: skill.name.clone(),
                    name: skill.name.clone(),
                    source_dir: Some(scan.dir.clone()),
                    source_path: Some(skill.path.clone()),
                    mcp_config: None,
                    detail: blocker_detail(&state.scans, blocker.as_ref()).unwrap_or_else(|| tilde(&skill.path)),
                    blocker,
                    loaded,
                    checked: loaded,
                });
            }
            for agent in &scan.agents {
                let blocker = owners.claim(Kind::Agent, &agent.file_name, &scan.dir).map(dup);
                let loaded = blocker.is_none() && loaded_agents.contains(&agent.file_name);
                items.push(LoaderItem {
                    kind: Kind::Agent,
                    key: agent.file_name.clone(),
                    name: agent.name(),
                    source_dir: Some(scan.dir.clone()),
                    source_path: Some(agent.path.clone()),
                    mcp_config: None,
                    detail: blocker_detail(&state.scans, blocker.as_ref()).unwrap_or_else(|| tilde(&agent.path)),
                    blocker,
                    loaded,
                    checked: loaded,
                });
            }
            for server in &scan.mcp_servers {
                let blocker = owners.claim(Kind::Mcp, &server.name, &scan.dir).map(dup);
                let loaded = blocker.is_none() && loaded_mcp.contains(&server.name);
                items.push(LoaderItem {
                    kind: Kind::Mcp,
                    key: server.name.clone(),
                    name: server.name.clone(),
                    source_dir: Some(scan.dir.clone()),
                    source_path: Some(server.path.clone()),
                    mcp_config: Some(server.config.clone()),
                    detail: blocker_detail(&state.scans, blocker.as_ref()).unwrap_or_else(|| server.summary()),
                    blocker,
                    loaded,
                    checked: loaded,
                });
            }
        }

        // Things already in the project but provided by no folder: list them too, still uncheckable (otherwise leftovers from removed folders would be invisible)
        let orphan = |kind: Kind, key: String, name: String| LoaderItem {
            kind,
            key,
            name,
            source_dir: None,
            source_path: None,
            mcp_config: None,
            detail: ORPHAN_NOTE.into(),
            blocker: None,
            loaded: true,
            checked: true,
        };
        for name in loaded_skills.iter().filter(|n| !owners.is_claimed(Kind::Skill, n)) {
            items.push(orphan(Kind::Skill, name.clone(), name.clone()));
        }
        for name in loaded_agents.iter().filter(|n| !owners.is_claimed(Kind::Agent, n)) {
            items.push(orphan(Kind::Agent, name.clone(), name.strip_suffix(".md").unwrap_or(name).to_string()));
        }
        for name in loaded_mcp.iter().filter(|n| !owners.is_claimed(Kind::Mcp, n)) {
            items.push(orphan(Kind::Mcp, name.clone(), name.clone()));
        }
        // Plugins are claimed by name but enabled by id -- so match against the ids in the settings file here
        let offered: HashSet<String> = items.iter().filter(|i| i.kind == Kind::Plugin).map(|i| i.key.clone()).collect();
        for id in enabled.iter().filter(|id| !offered.contains(*id)) {
            items.push(orphan(Kind::Plugin, id.clone(), id.clone()));
        }

        state.items = items;
        state.warning = (!warnings.is_empty()).then(|| warnings.join(";"));
        state
    }

    /// Writes the checked state to disk: skills/Agents are copied or deleted (touching only that one entry under the target dir, never overwriting an existing one);
    /// plugins rewrite the settings file once, only if a toggle actually changed
    pub fn apply(&self) -> ApplyOutcome {
        let mut out = ApplyOutcome::default();
        for item in self.items.iter().filter(|i| i.checked != i.loaded) {
            let Some(dir) = self.target_dir(item.kind) else { continue };
            let target = dir.join(&item.key);
            let result = if item.checked {
                match &item.source_path {
                    None => Ok(()),                        // Orphan: no source to copy from
                    Some(_) if target.exists() => Ok(()), // Don't overwrite what exists
                    Some(src) => std::fs::create_dir_all(&dir).and_then(|_| copy_all(src, &target)).map(|_| out.copied += 1),
                }
            } else if target.exists() {
                remove_all(&target).map(|_| out.removed += 1)
            } else {
                Ok(())
            };
            if let Err(e) = result {
                out.failures.push(format!("{}: {e}", item.name));
            }
        }

        let plugins: Vec<&LoaderItem> = self.items.iter().filter(|i| i.kind == Kind::Plugin).collect();
        if plugins.iter().any(|i| i.checked != i.loaded) {
            for i in plugins.iter().filter(|i| i.checked != i.loaded) {
                if i.checked { out.switched_on += 1 } else { out.switched_off += 1 }
            }
            let desired: BTreeSet<String> = plugins.iter().filter(|i| i.checked).map(|i| i.key.clone()).collect();
            // Only marketplaces this panel knows about can be registered or unregistered; others in the file were put there by someone else, leave them alone
            let managed: Vec<(String, PathBuf)> =
                self.scans.iter().filter_map(|s| Some((s.marketplace.clone()?, s.dir.clone()))).collect();
            if let Err(e) = write_plugin_settings(&self.settings_path(), &desired, &managed) {
                out.failures.push(tr!("插件设置: {e}", "Plugin settings: {e}"));
            }
        }

        self.apply_mcp(&mut out);

        if out.copied + out.removed > 0 {
            out.reloads.push("/reload-skills");
        }
        if out.switched_on + out.switched_off > 0 {
            out.reloads.push("/reload-plugins");
        }
        out
    }

    /// MCP: changes write `.mcp.json` once and the approval list once. Existing same-name entries aren't overwritten, so they aren't approved either -- we didn't put them there
    fn apply_mcp(&self, out: &mut ApplyOutcome) {
        let changed: Vec<&LoaderItem> = self.items.iter().filter(|i| i.kind == Kind::Mcp && i.checked != i.loaded).collect();
        if changed.is_empty() {
            return;
        }
        let add: Vec<(String, Value)> =
            changed.iter().filter(|i| i.checked).filter_map(|i| Some((i.key.clone(), i.mcp_config.clone()?))).collect();
        let remove: Vec<String> = changed.iter().filter(|i| !i.checked).map(|i| i.key.clone()).collect();
        let added = match write_mcp_servers(&self.mcp_path(), &add, &remove) {
            Ok(added) => added,
            Err(e) => {
                out.failures.push(tr!("MCP 配置: {e}", "MCP config: {e}"));
                return;
            }
        };
        out.mcp_added = added.len();
        out.mcp_removed = remove.len();
        if let Err(e) = write_mcp_approvals(&self.settings_path(), &added, &remove) {
            out.failures.push(tr!("MCP 批准: {e}", "MCP approval: {e}"));
        }
    }
}

/// Immediate hint when adding a folder in settings: how many items in the new folder clash with names from folders above and can't be loaded from it
pub fn duplicate_counts(dirs: &[PathBuf]) -> BTreeMap<PathBuf, usize> {
    let mut owners = Ownership::default();
    let mut counts = BTreeMap::new();
    for scan in scan_all(dirs) {
        let mut n = 0;
        for p in &scan.plugins {
            n += owners.claim(Kind::Plugin, &p.name, &scan.dir).is_some() as usize;
        }
        for s in &scan.skills {
            n += owners.claim(Kind::Skill, &s.name, &scan.dir).is_some() as usize;
        }
        for a in &scan.agents {
            n += owners.claim(Kind::Agent, &a.file_name, &scan.dir).is_some() as usize;
        }
        for m in &scan.mcp_servers {
            n += owners.claim(Kind::Mcp, &m.name, &scan.dir).is_some() as usize;
        }
        counts.insert(scan.dir.clone(), n);
    }
    counts
}

fn blocker_detail(scans: &[Scan], blocker: Option<&Blocker>) -> Option<String> {
    Some(match blocker? {
        Blocker::Duplicate(owner) => tr!(
            "「{}」已经提供了同名项 —— 一个名字只能由一个文件夹加载。想改用这个,请在设置里移除那个文件夹或调整顺序。",
            "“{}” already provides an item with this name, and each name can only be loaded from one folder. \
             To use this one instead, remove that folder in Settings or change the folder order.",
            folder_title(scans, owner)
        ),
        Blocker::NoMarketplace => t(
            "这个文件夹里没有 .claude-plugin/marketplace.json,项目设置无法引用它 —— 引用插件靠的是「插件名@市场名」。请改为添加收录了这个插件的 marketplace 文件夹。",
            "This folder has no .claude-plugin/marketplace.json, so project settings can't reference it \
             (plugins are referenced as plugin@marketplace). Add the marketplace folder that lists this plugin instead.",
        )
        .into(),
    })
}

pub fn folder_title(scans: &[Scan], dir: &Path) -> String {
    let name = file_stem_name(dir);
    let collides = scans.iter().any(|s| s.dir != dir && file_stem_name(&s.dir) == name);
    if collides { tilde(dir) } else { name }
}

/// Abbreviates the home directory to `~`
pub fn tilde(path: &Path) -> String {
    let home = home_dir();
    match path.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

fn copy_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    if src.is_dir() {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_all(&entry.path(), &dst.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(src, dst).map(|_| ())
    }
}

fn remove_all(path: &Path) -> std::io::Result<()> {
    if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    const AGENT: &str = "---\nname: x\ndescription: y\n---\nbody";

    #[test]
    fn scans_skills_and_agents_by_markers() {
        let d = tempfile::tempdir().unwrap();
        let lib = d.path();
        write(&lib.join("skills/alpha/SKILL.md"), "a");
        write(&lib.join("beta/SKILL.md"), "b");
        write(&lib.join("not-a-skill/notes.txt"), "n");
        write(&lib.join("agents/reviewer.md"), AGENT);
        write(&lib.join("README.md"), "# readme");
        let s = scan(lib);
        let skills: Vec<_> = s.skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(skills, ["alpha", "beta"]);
        assert_eq!(s.agents.len(), 1);
        assert_eq!(s.agents[0].name(), "reviewer");
        assert!(s.plugins.is_empty());
    }

    #[test]
    fn legacy_library_lists_every_subfolder_and_md() {
        let d = tempfile::tempdir().unwrap();
        write(&d.path().join("one/x.txt"), "");
        write(&d.path().join("two/y.txt"), "");
        write(&d.path().join("helper.md"), "no front matter");
        write(&d.path().join("README.md"), "doc");
        let s = scan(d.path());
        assert_eq!(s.skills.len(), 2);
        let agents: Vec<_> = s.agents.iter().map(|a| a.file_name.as_str()).collect();
        assert_eq!(agents, ["helper.md"]);
    }

    #[test]
    fn plugin_folder_contributes_only_plugins() {
        let d = tempfile::tempdir().unwrap();
        write(
            &d.path().join(".claude-plugin/marketplace.json"),
            r#"{"name":"mkt","plugins":[{"name":"p1","description":"first"},{"name":""}]}"#,
        );
        write(&d.path().join("skills/inner/SKILL.md"), "");
        let s = scan(d.path());
        assert_eq!(s.marketplace.as_deref(), Some("mkt"));
        assert_eq!(s.plugins.len(), 1);
        assert_eq!(s.plugins[0].id(), "p1@mkt");
        assert!(s.skills.is_empty() && s.agents.is_empty());
    }

    #[test]
    fn broken_manifest_leaves_skills_loadable() {
        let d = tempfile::tempdir().unwrap();
        write(&d.path().join(".claude-plugin/marketplace.json"), "{ not json");
        write(&d.path().join("s/SKILL.md"), "");
        let s = scan(d.path());
        assert!(s.marketplace.is_none());
        assert_eq!(s.skills.len(), 1);
    }

    #[test]
    fn duplicates_are_blocked_and_counted() {
        let d = tempfile::tempdir().unwrap();
        let (a, b, proj) = (d.path().join("a"), d.path().join("b"), d.path().join("proj"));
        write(&a.join("dup/SKILL.md"), "");
        write(&b.join("dup/SKILL.md"), "");
        write(&b.join("uniq/SKILL.md"), "");
        std::fs::create_dir_all(&proj).unwrap();
        let st = LoaderState::load(&proj, &[a.clone(), b.clone()]);
        let blocked: Vec<_> = st.items.iter().filter(|i| i.blocker.is_some()).collect();
        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0].source_dir.as_deref(), Some(b.as_path()));
        assert_eq!(duplicate_counts(&[a.clone(), b.clone()])[&b], 1);
    }

    #[test]
    fn apply_copies_removes_and_toggles_plugins() {
        let d = tempfile::tempdir().unwrap();
        let (lib, mkt, proj) = (d.path().join("lib"), d.path().join("mkt"), d.path().join("proj"));
        write(&lib.join("s1/SKILL.md"), "skill");
        write(&lib.join("s1/extra/data.txt"), "nested");
        write(&lib.join("agents/rev.md"), AGENT);
        write(&mkt.join(".claude-plugin/marketplace.json"), r#"{"name":"m","plugins":[{"name":"p"}]}"#);
        // The project has other settings already; they must be preserved
        write(&proj.join(".claude/settings.local.json"), r#"{"permissions":{"allow":["Bash(ls)"]}}"#);

        let dirs = [lib.clone(), mkt.clone()];
        let mut st = LoaderState::load(&proj, &dirs);
        assert!(!st.has_changes());
        for item in &mut st.items {
            item.checked = true;
        }
        let out = st.apply();
        assert_eq!((out.copied, out.switched_on), (2, 1), "{:?}", out.failures);
        assert_eq!(out.reloads, ["/reload-skills", "/reload-plugins"]);
        assert_eq!(std::fs::read_to_string(proj.join(".claude/skills/s1/extra/data.txt")).unwrap(), "nested");
        assert!(proj.join(".claude/agents/rev.md").is_file());
        let settings: Value =
            serde_json::from_str(&std::fs::read_to_string(proj.join(".claude/settings.local.json")).unwrap()).unwrap();
        assert_eq!(settings["enabledPlugins"]["p@m"], true);
        assert_eq!(settings["extraKnownMarketplaces"]["m"]["source"]["path"], mkt.to_string_lossy().as_ref());
        assert_eq!(settings["permissions"]["allow"][0], "Bash(ls)");

        // Reopen: all loaded; uncheck all -> deleted, marketplace unregistered, other settings still there
        let mut st = LoaderState::load(&proj, &dirs);
        assert!(st.items.iter().all(|i| i.loaded));
        for item in &mut st.items {
            item.checked = false;
        }
        let out = st.apply();
        assert_eq!((out.removed, out.switched_off), (2, 1));
        assert!(!proj.join(".claude/skills/s1").exists());
        let settings: Value =
            serde_json::from_str(&std::fs::read_to_string(proj.join(".claude/settings.local.json")).unwrap()).unwrap();
        assert!(settings.get("enabledPlugins").is_none());
        assert!(settings.get("extraKnownMarketplaces").is_none());
        assert_eq!(settings["permissions"]["allow"][0], "Bash(ls)");
    }

    #[test]
    fn mcp_servers_are_added_approved_and_removed() {
        let d = tempfile::tempdir().unwrap();
        let (lib, mkt, proj) = (d.path().join("lib"), d.path().join("mkt"), d.path().join("proj"));
        write(&lib.join(".mcp.json"), r#"{"mcpServers":{"blender":{"command":"/bin/blender-mcp","args":["--x"]},"web":{"type":"http","url":"https://e.x/mcp"}}}"#);
        // A .mcp.json inside a plugin folder belongs to the plugin and isn't listed separately
        write(&mkt.join(".claude-plugin/marketplace.json"), r#"{"name":"m","plugins":[]}"#);
        write(&mkt.join(".mcp.json"), r#"{"mcpServers":{"inner":{"command":"x"}}}"#);
        // The project's existing servers and settings must be kept; blender in the disabled list must be removed once approved
        write(&proj.join(".mcp.json"), r#"{"mcpServers":{"mine":{"command":"keep"}}}"#);
        write(&proj.join(".claude/settings.local.json"), r#"{"disabledMcpjsonServers":["blender","other"]}"#);

        let dirs = [lib.clone(), mkt.clone()];
        let mut st = LoaderState::load(&proj, &dirs);
        let names: Vec<&str> = st.items.iter().filter(|i| i.kind == Kind::Mcp).map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["blender", "web", "mine"]); // mine is an orphan
        assert_eq!(st.items[0].detail, "/bin/blender-mcp --x");
        assert_eq!(st.items[1].detail, "https://e.x/mcp");
        for item in st.items.iter_mut().filter(|i| i.name == "blender") {
            item.checked = true;
        }
        let out = st.apply();
        assert_eq!(out.mcp_added, 1, "{:?}", out.failures);
        let read = |p: &Path| -> Value { serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap() };
        let mcp = read(&proj.join(".mcp.json"));
        assert_eq!(mcp["mcpServers"]["blender"]["args"][0], "--x");
        assert_eq!(mcp["mcpServers"]["mine"]["command"], "keep");
        let settings = read(&proj.join(".claude/settings.local.json"));
        assert_eq!(settings["enabledMcpjsonServers"], json!(["blender"]));
        assert_eq!(settings["disabledMcpjsonServers"], json!(["other"]));

        // Uncheck: removed from both files; orphan mine also unchecked -> file is just an empty shell, delete it
        let mut st = LoaderState::load(&proj, &dirs);
        for item in st.items.iter_mut().filter(|i| i.kind == Kind::Mcp) {
            item.checked = false;
        }
        let out = st.apply();
        assert_eq!(out.mcp_removed, 2, "{:?}", out.failures);
        assert!(!proj.join(".mcp.json").exists());
        let settings = read(&proj.join(".claude/settings.local.json"));
        assert!(settings.get("enabledMcpjsonServers").is_none());
    }

    #[test]
    fn existing_mcp_server_is_never_overwritten() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(".mcp.json");
        write(&path, r#"{"mcpServers":{"a":{"command":"old"}}}"#);
        let added = write_mcp_servers(&path, &[("a".into(), json!({"command":"new"}))], &[]).unwrap();
        assert!(added.is_empty());
        assert!(std::fs::read_to_string(&path).unwrap().contains("old"));
        write(&path, "{ broken");
        assert!(write_mcp_servers(&path, &[], &["a".into()]).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ broken");
    }

    #[test]
    fn orphans_are_listed_and_browsing_writes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let proj = d.path().join("proj");
        write(&proj.join(".claude/skills/leftover/SKILL.md"), "");
        let st = LoaderState::load(&proj, &[]);
        assert_eq!(st.items.len(), 1);
        assert!(st.items[0].source_dir.is_none() && st.items[0].loaded);
        // apply with no changes: must not create a settings file
        let out = st.apply();
        assert_eq!(out.summary(), "没有变化");
        assert!(!proj.join(".claude/settings.local.json").exists());
    }

    #[test]
    fn malformed_settings_is_reported_not_overwritten() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("settings.local.json");
        write(&path, "{ broken");
        assert!(enabled_plugin_ids(&path).is_err());
        assert!(write_plugin_settings(&path, &BTreeSet::new(), &[]).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ broken");
    }
}
