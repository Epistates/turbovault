//! The vault's own rules, read from `.turbovault.yaml` at its root.
//!
//! Server configuration says what an operator lets TurboVault do. This file
//! says what the vault is: which folders hold sources that must stay as they
//! were captured, and which note tells an agent how the vault is organized.
//! It travels with the vault, so every client that opens the vault gets the
//! same rules without anyone repeating them in a launch command, and a Git
//! worktree of the vault carries them too.
//!
//! The file is the vault owner's. Its name is protected like `.turbovault/`,
//! so no tool can read or change it; an agent learns the rules from
//! `get_vault_context` and can't loosen them.

use super::*;
use serde::Deserialize;

/// The file a vault keeps its own rules in, at its root. Protected: the
/// note tools can't reach it.
pub const VAULT_POLICY_FILE: &str = ".turbovault.yaml";

/// The largest policy file that is read. A real one is a few lines.
const MAX_POLICY_BYTES: u64 = 64 * 1024;

/// The notes looked for at the vault root, in this order, when the vault's
/// rules name no conventions note. `AGENTS.md` is the name agent tools have
/// settled on for a project's instructions; `CLAUDE.md` is the older one.
pub const CONVENTIONS_NOTES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];

/// A vault's own rules, read from [`VAULT_POLICY_FILE`] at its root.
///
/// Server configuration says what an operator lets TurboVault do. This says
/// what the vault is: which folders hold sources that must stay as they were
/// captured, and which note tells an agent how the vault is organized. It
/// travels with the vault, so every client that opens it gets the same
/// rules.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct VaultPolicy {
    /// Vault-relative paths, usually folders such as `raw`, whose files can
    /// be added through TurboVault but never changed, moved or deleted. They
    /// stay readable, searchable and linkable. Written with `/` and no
    /// leading or trailing slash.
    pub immutable: Vec<String>,
    /// Vault-relative path of the note that tells agents how the vault is
    /// organized and written, when the vault names one.
    pub conventions: Option<String>,
}

impl VaultPolicy {
    /// The `immutable` entry that covers `relative`, a vault-relative path,
    /// if one does: the entry itself or anything under it.
    ///
    /// Names compare the way the protected directories do, ignoring case and
    /// the trailing dots and spaces Windows drops, so `RAW/a.md` and
    /// `raw./a.md` are under `raw` wherever the vault lives.
    pub fn immutable_root(&self, relative: &str) -> Option<&str> {
        let path = folded_components(relative);
        self.immutable
            .iter()
            .find(|entry| {
                let entry = folded_components(entry);
                !entry.is_empty() && path.len() >= entry.len() && path[..entry.len()] == entry[..]
            })
            .map(String::as_str)
    }

    /// Read a policy from the text of a `.turbovault.yaml`.
    ///
    /// An unknown key is an error rather than something to skip: a
    /// misspelled `immutable` would otherwise leave a vault its owner
    /// believes protected with no protection at all.
    pub fn parse(text: &str) -> std::result::Result<Self, String> {
        #[derive(Deserialize, Default)]
        #[serde(deny_unknown_fields)]
        struct PolicyFile {
            #[serde(default)]
            immutable: Option<OneOrMany>,
            #[serde(default)]
            conventions: Option<String>,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum OneOrMany {
            One(String),
            Many(Vec<String>),
        }

        // An empty file, or one that is all comments, is a vault with no
        // rules of its own.
        let file: Option<PolicyFile> = turbovault_parser::parse_frontmatter_yaml(text)?;
        let file = file.unwrap_or_default();

        let immutable = match file.immutable {
            None => Vec::new(),
            Some(OneOrMany::One(path)) => vec![path],
            Some(OneOrMany::Many(paths)) => paths,
        };
        let immutable = immutable
            .iter()
            .map(|path| plain_relative(path).map_err(|reason| format!("immutable: {reason}")))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let conventions = file
            .conventions
            .as_deref()
            .map(|path| plain_relative(path).map_err(|reason| format!("conventions: {reason}")))
            .transpose()?;

        Ok(Self {
            immutable,
            conventions,
        })
    }
}

/// `path` as a plain vault-relative path with `/` separators, or why it
/// isn't one.
fn plain_relative(path: &str) -> std::result::Result<String, String> {
    let segments: Vec<&str> = path
        .split(['/', '\\'])
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .collect();
    if segments.is_empty() {
        return Err(format!(
            "{path:?} names the whole vault; use a folder inside it (for a read-only vault, set allowed_operations: read in the server configuration)"
        ));
    }
    if segments.contains(&"..") || path.contains(':') {
        return Err(format!("{path:?} is not a path inside the vault"));
    }
    Ok(segments.join("/"))
}

/// A path's components, folded the way `protected_component` folds names.
fn folded_components(path: &str) -> Vec<String> {
    path.split(['/', '\\'])
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .map(|segment| segment.trim_end_matches(['.', ' ']).to_lowercase())
        .collect()
}

/// The policy as last read, with what the file looked like then.
pub(super) struct PolicyState {
    /// Whether anything has been read yet.
    loaded: bool,
    /// Size and modified time of the file the policy was read from, or
    /// `None` when there was no file.
    fingerprint: Option<(u64, SystemTime)>,
    /// The policy, or why the file couldn't be used.
    policy: std::result::Result<Arc<VaultPolicy>, String>,
}

impl Default for PolicyState {
    fn default() -> Self {
        Self {
            loaded: false,
            fingerprint: None,
            policy: Ok(Arc::new(VaultPolicy::default())),
        }
    }
}

impl VaultManager {
    /// The vault's own rules, from `.turbovault.yaml` at its root: read on
    /// first use and again whenever the file changes. A vault without the
    /// file has no rules of its own.
    ///
    /// A file that can't be used is an error, and every write is refused
    /// until it is fixed, because the rules it meant to set can't be known.
    pub fn policy(&self) -> Result<Arc<VaultPolicy>> {
        let path = self.vault_path.join(VAULT_POLICY_FILE);
        let fingerprint = std::fs::metadata(&path)
            .ok()
            .filter(std::fs::Metadata::is_file)
            .map(|metadata| {
                (
                    metadata.len(),
                    metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                )
            });

        let mut state = self
            .policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !state.loaded || state.fingerprint != fingerprint {
            state.policy = match fingerprint {
                None => Ok(Arc::new(VaultPolicy::default())),
                Some((size, _)) if size > MAX_POLICY_BYTES => Err(format!(
                    "it is {size} bytes, over the {MAX_POLICY_BYTES}-byte limit"
                )),
                Some(_) => std::fs::read_to_string(&path)
                    .map_err(|error| error.to_string())
                    .and_then(|text| VaultPolicy::parse(&text))
                    .map(Arc::new),
            };
            state.fingerprint = fingerprint;
            state.loaded = true;
        }
        state.policy.clone().map_err(|reason| {
            Error::config_error(format!(
                "the vault's {VAULT_POLICY_FILE} can't be used: {reason}. Writes are refused until the vault's owner fixes the file"
            ))
        })
    }

    /// The vault's conventions note, as its vault-relative path and its
    /// text: the note the vault's rules name, or else the first of
    /// [`CONVENTIONS_NOTES`] at the vault root. `None` when the vault has
    /// none.
    ///
    /// This is the vault owner telling whoever works here how the vault is
    /// organized and written. It is a note like any other, so an agent can
    /// read and improve it.
    pub async fn conventions_note(&self) -> Option<(String, String)> {
        let named = self
            .policy()
            .ok()
            .and_then(|policy| policy.conventions.clone());
        let candidates: Vec<String> = match named {
            Some(path) => vec![path],
            None => CONVENTIONS_NOTES
                .iter()
                .map(|name| name.to_string())
                .collect(),
        };
        for candidate in candidates {
            let path = Path::new(&candidate);
            if let Ok(text) = self.read_file(path).await {
                // The name as the vault spells it, whatever case it was
                // asked for in.
                let relative = self
                    .resolve_path(path)
                    .map(|resolved| self.relative_path(&resolved))
                    .unwrap_or(candidate);
                return Some((relative, text));
            }
        }
        None
    }

    /// `plan` held to the vault's own rules, before any of it lands.
    ///
    /// Under an immutable path a file can be created and nothing else: a
    /// change that would replace, remove or move one is refused, and a
    /// creation is held to the path being empty when the plan applies, so a
    /// file that appears in between is not overwritten either. Returns
    /// `None` when the plan needs no change.
    pub(super) fn plan_under_policy(&self, plan: &ChangePlan) -> Result<Option<ChangePlan>> {
        let policy = self.policy()?;
        if policy.immutable.is_empty() {
            return Ok(None);
        }

        let refuse = |path: &str, root: &str, verb: &str| {
            Error::operation_not_allowed(format!(
                "{path} can't be {verb}: it is under `{root}`, which this vault keeps immutable ({VAULT_POLICY_FILE}). Files there can be added, but not changed, moved or deleted. Write what you need in a note outside `{root}` and link to this one"
            ))
        };
        let exists = |path: &str| self.vault_path.join(path).symlink_metadata().is_ok();

        // Paths the plan creates under an immutable root.
        let mut created: Vec<&str> = Vec::new();
        for change in &plan.changes {
            match change {
                Change::Upsert { path, .. } => {
                    if let Some(root) = policy.immutable_root(path) {
                        let replaces = plan.preconditions.iter().any(|(guarded, precondition)| {
                            guarded == path
                                && matches!(
                                    precondition,
                                    Precondition::ExpectBlob(_) | Precondition::ExpectExists
                                )
                        });
                        if replaces || exists(path) {
                            return Err(refuse(path, root, "changed"));
                        }
                        created.push(path);
                    }
                }
                Change::Remove { path } => {
                    if let Some(root) = policy.immutable_root(path) {
                        return Err(refuse(path, root, "deleted"));
                    }
                }
                Change::Rename { from, to } => {
                    if let Some(root) = policy.immutable_root(from) {
                        return Err(refuse(from, root, "moved"));
                    }
                    if let Some(root) = policy.immutable_root(to) {
                        if exists(to) {
                            return Err(refuse(to, root, "replaced"));
                        }
                        created.push(to);
                    }
                }
            }
        }
        if created.is_empty() {
            return Ok(None);
        }

        let mut held = plan.clone();
        held.preconditions
            .retain(|(guarded, _)| !created.contains(&guarded.as_str()));
        for path in created {
            held.preconditions
                .push((path.to_string(), Precondition::ExpectAbsent));
        }
        Ok(Some(held))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_policy_reads_one_path_or_a_list() {
        let policy = VaultPolicy::parse("immutable: raw\nconventions: AGENTS.md\n").unwrap();
        assert_eq!(policy.immutable, ["raw"]);
        assert_eq!(policy.conventions.as_deref(), Some("AGENTS.md"));

        let policy = VaultPolicy::parse("immutable:\n  - raw/\n  - ./references/papers\n").unwrap();
        assert_eq!(policy.immutable, ["raw", "references/papers"]);
        assert_eq!(policy.conventions, None);
    }

    #[test]
    fn an_empty_file_is_no_rules() {
        assert_eq!(VaultPolicy::parse("").unwrap(), VaultPolicy::default());
        assert_eq!(
            VaultPolicy::parse("# nothing yet\n").unwrap(),
            VaultPolicy::default()
        );
    }

    /// A typo must not leave a vault unprotected without anyone knowing.
    #[test]
    fn an_unknown_key_is_an_error() {
        let error = VaultPolicy::parse("imutable: raw\n").unwrap_err();
        assert!(error.contains("imutable"), "{error}");
    }

    #[test]
    fn a_path_outside_the_vault_or_the_whole_vault_is_refused() {
        for bad in [
            "immutable: ../other\n",
            "immutable: raw/../..\n",
            "immutable: /\n",
            "immutable: .\n",
            "immutable: ''\n",
            "immutable: 'C:\\raw'\n",
            "conventions: ../AGENTS.md\n",
        ] {
            assert!(VaultPolicy::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn an_immutable_path_covers_itself_and_everything_under_it() {
        let policy = VaultPolicy::parse("immutable: [raw, refs/papers]\n").unwrap();
        assert_eq!(policy.immutable_root("raw/a.md"), Some("raw"));
        assert_eq!(policy.immutable_root("raw/deep/er/a.md"), Some("raw"));
        assert_eq!(policy.immutable_root("raw"), Some("raw"));
        assert_eq!(
            policy.immutable_root("refs/papers/x.pdf"),
            Some("refs/papers")
        );
        // Not a prefix of the name, a prefix of the path.
        assert_eq!(policy.immutable_root("rawhide/a.md"), None);
        assert_eq!(policy.immutable_root("refs/notes.md"), None);
        assert_eq!(policy.immutable_root("wiki/raw/a.md"), None);
        // Case, and the trailing dots and spaces Windows drops.
        assert_eq!(policy.immutable_root("RAW/a.md"), Some("raw"));
        assert_eq!(policy.immutable_root("raw./a.md"), Some("raw"));
        assert_eq!(policy.immutable_root("./raw/a.md"), Some("raw"));
    }
}
