//! Workflow prompts: the vault's common multi-step jobs, each written as the
//! instructions an agent needs to do it with TurboVault's tools.
//!
//! A prompt is a user message naming the tools to call, in order, and what to
//! do with what they return. It does no work itself: the agent runs the
//! tools, so it sees every result and can stop or adjust along the way.

use std::collections::BTreeMap;

use turbomcp::neutral::{
    CompleteParams, CompleteResult, CompletionReference, GetPromptResult, Prompt, PromptArgument,
    PromptMessage,
};
use turbomcp::prelude::*;

/// Values `period` takes in `review_period`.
pub(crate) const PERIODS: &[&str] = &["daily", "weekly", "monthly"];

/// Values `focus` takes in `triage_vault`.
pub(crate) const FOCUSES: &[&str] = &["all", "links", "orphans", "structure"];

/// A prompt named `name` that does what `description` says.
fn prompt(name: &str, description: &str) -> Prompt {
    Prompt::new(name).with_description(description)
}

/// The prompt arguments a workflow prompt takes, optional or required.
trait Arguments {
    fn with_optional_arg(self, name: &str, description: &str) -> Self;
    fn with_required_arg(self, name: &str, description: &str) -> Self;
}

impl Arguments for Prompt {
    fn with_optional_arg(self, name: &str, description: &str) -> Self {
        self.with_argument(PromptArgument::new(name).with_description(description))
    }

    fn with_required_arg(self, name: &str, description: &str) -> Self {
        self.with_argument(
            PromptArgument::new(name)
                .with_description(description)
                .with_required(true),
        )
    }
}

/// Every workflow prompt the vault offers.
pub(crate) fn prompts() -> Vec<Prompt> {
    let mut triage = prompt(
        "triage_vault",
        "Survey the vault's health and propose the most valuable fixes: broken links, \
         orphaned and dead-end notes, and structure.",
    )
    .with_optional_arg(
        "focus",
        "What to look at: `all` (default), `links`, `orphans` or `structure`.",
    );
    triage.title = Some("Triage the vault".to_string());

    let mut repair = prompt(
        "repair_broken_links",
        "Find links that point to notes that don't exist and fix each one: repoint it to the \
         note that was meant, or create the missing note when it should exist.",
    )
    .with_optional_arg(
        "note",
        "Vault-relative path of one note to repair, such as `projects/Plan.md`. Omit to work \
         through the whole vault.",
    );
    repair.title = Some("Repair broken links".to_string());

    let mut review = prompt(
        "review_period",
        "Review what changed in the vault over a period and write up what moved forward, \
         what is stale and what needs attention.",
    )
    .with_required_arg("period", "`daily`, `weekly` or `monthly`.")
    .with_optional_arg(
        "folder",
        "Vault-relative folder to limit the review to, such as `projects`.",
    );
    review.title = Some("Review a period".to_string());

    let mut summarize = prompt(
        "summarize_note",
        "Summarize a note in the context of the vault: what it says, what links to it and \
         what it links to.",
    )
    .with_required_arg(
        "path",
        "Vault-relative path of the note, such as `projects/Plan.md`.",
    );
    summarize.title = Some("Summarize a note".to_string());

    let mut ground = prompt(
        "ground_draft",
        "Check a draft against the vault: find the notes that support or contradict each \
         claim, cite them with wikilinks, and flag claims the vault has nothing on.",
    )
    .with_required_arg("draft", "The draft text to check.")
    .with_optional_arg(
        "folder",
        "Vault-relative folder to draw sources from, such as `research`.",
    );
    ground.title = Some("Ground a draft".to_string());

    let mut ingest = prompt(
        "ingest_source",
        "Work a source into the vault's knowledge base: summarize it, update every page it \
         touches, add the pages it calls for, and record it in the index and the log.",
    )
    .with_required_arg(
        "source",
        "Vault-relative path of the source to ingest, such as `raw/Field report.md`.",
    )
    .with_optional_arg(
        "focus",
        "What to emphasize, in your own words, such as `the cost figures`.",
    );
    ingest.title = Some("Ingest a source".to_string());

    let mut ask = prompt(
        "ask_vault",
        "Answer a question from the vault's pages, citing each one, and file the answer back \
         as a page when it is worth keeping.",
    )
    .with_required_arg("question", "The question to answer.")
    .with_optional_arg(
        "file_as",
        "Vault-relative path to file the answer under, such as `analyses/Cost comparison.md`. \
         Omit to answer without filing.",
    );
    ask.title = Some("Answer from the vault".to_string());

    let mut lint = prompt(
        "lint_vault",
        "Health-check the vault's knowledge base: fix what is mechanical, and report \
         contradictions, stale claims, missing pages and what to look into next.",
    );
    lint.title = Some("Lint the vault".to_string());

    let mut start = prompt(
        "start_knowledge_base",
        "Set a vault up as a knowledge base an agent maintains: a folder of sources kept as \
         they were captured, pages written from them, an index, a log and a conventions note.",
    )
    .with_optional_arg(
        "topic",
        "What the knowledge base is about, such as `battery storage research`.",
    );
    start.title = Some("Start a knowledge base".to_string());

    vec![
        triage, repair, review, summarize, ground, ingest, ask, lint, start,
    ]
}

/// Whether `name` is one of the vault's workflow prompts.
pub(crate) fn is_core_prompt(name: &str) -> bool {
    matches!(
        name,
        "triage_vault"
            | "repair_broken_links"
            | "review_period"
            | "summarize_note"
            | "ground_draft"
            | "ingest_source"
            | "ask_vault"
            | "lint_vault"
            | "start_knowledge_base"
    )
}

/// Build the prompt `name` with `arguments`.
pub(crate) fn get(name: &str, arguments: &BTreeMap<String, String>) -> McpResult<GetPromptResult> {
    let argument = |key: &str| -> Option<String> {
        arguments
            .get(key)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let required = |key: &str| -> McpResult<String> {
        argument(key).ok_or_else(|| {
            McpError::invalid_params(format!("prompt {name} needs the argument `{key}`"))
        })
    };
    let one_of = |key: &str, value: String, allowed: &[&str]| -> McpResult<String> {
        if allowed.contains(&value.as_str()) {
            Ok(value)
        } else {
            Err(McpError::invalid_params(format!(
                "`{key}` must be one of {}, not {value:?}",
                allowed.join(", ")
            )))
        }
    };

    let (description, text) = match name {
        "triage_vault" => {
            let focus = one_of(
                "focus",
                argument("focus").unwrap_or_else(|| "all".to_string()),
                FOCUSES,
            )?;
            let steps = match focus.as_str() {
                "links" => {
                    "1. Call vault_health for the overall picture.\n\
                            2. Call graph_report with kind `broken_links` and group the results by the missing target.\n\
                            3. For each group, use search to find the note that was probably meant."
                }
                "orphans" => {
                    "1. Call vault_health for the overall picture.\n\
                              2. Call validate_vault with checks `orphans` and `mentions`: the notes nothing links to, and the notes that name another note without linking to it.\n\
                              3. For the most important orphans, call search with `related_to` set to the orphan to find the notes it belongs with."
                }
                "structure" => {
                    "1. Call explain_vault for the folder structure and hub notes.\n\
                                2. Call graph_report with kind `hubs`, then with kind `centrality`, to see what the vault is organized around.\n\
                                3. Look for folders that hold unrelated notes, and hubs that are missing."
                }
                _ => {
                    "1. Call get_vault_context, then vault_health.\n\
                      2. Call graph_report with kinds `broken_links`, `dead_ends` and `isolated_clusters`.\n\
                      3. Call explain_vault for the structure and the hub notes."
                }
            };
            (
                "Survey the vault and propose fixes",
                format!(
                    "Triage this Obsidian vault, focusing on {focus}.\n\n{steps}\n\n\
                     Then propose the five fixes that would help most, most valuable first, \
                     each with the notes it touches and the tool call that would make it \
                     (edit_note, move_note, write_note). Don't change anything until I agree."
                ),
            )
        }
        "repair_broken_links" => {
            let scope = match argument("note") {
                Some(note) => {
                    format!(
                        "Call graph_report with kind `broken_links` and keep only those whose source is `{note}`."
                    )
                }
                None => "Call graph_report with kind `broken_links` and work through every \
                         page of results (meta.pagination.next_offset)."
                    .to_string(),
            };
            (
                "Fix links to missing notes",
                format!(
                    "Repair broken links in this Obsidian vault.\n\n\
                     1. {scope}\n\
                     2. For each broken link, check its suggestions, then search for the note \
                     that was meant.\n\
                     3. If an existing note is clearly the target, read the linking note with \
                     read_note and fix the link with edit_note, passing the hash read_note \
                     returned. Keep the link's display text.\n\
                     4. If the target should exist but doesn't, list it for me instead of \
                     creating it.\n\n\
                     Report each link you fixed and each you left, with the reason."
                ),
            )
        }
        "review_period" => {
            let period = one_of("period", required("period")?, PERIODS)?;
            let days = match period.as_str() {
                "daily" => 1,
                "weekly" => 7,
                _ => 30,
            };
            let scope = argument("folder")
                .map(|folder| format!(" in `{folder}`"))
                .unwrap_or_default();
            (
                "Review recent changes",
                format!(
                    "Write a {period} review of this Obsidian vault{scope}.\n\n\
                     1. Call audit_log to see the notes changed in the last {days} day(s).\n\
                     2. Read the most significant ones with read_note.\n\
                     3. Call find_stale_notes for notes that were active and have gone quiet.\n\
                     4. Call graph_report with kind `broken_links` for anything the changes left broken.\n\n\
                     Summarize what moved forward, what is stale, and the three things that \
                     most need attention, linking each note with [[wikilinks]]."
                ),
            )
        }
        "summarize_note" => {
            let path = required("path")?;
            (
                "Summarize a note with its links",
                format!(
                    "Summarize the note `{path}` in the context of this Obsidian vault.\n\n\
                     1. Call read_note for `{path}`.\n\
                     2. Call get_links for it, once with direction `incoming` and once with `outgoing`.\n\
                     3. Call get_related_notes for notes connected to it more than one link away.\n\n\
                     Write a short summary of what the note says, then what links to it and \
                     why, and what it builds on. Link every note you mention with [[wikilinks]]."
                ),
            )
        }
        "ground_draft" => {
            let draft = required("draft")?;
            let scope = argument("folder")
                .map(|folder| format!(", using notes in `{folder}`"))
                .unwrap_or_default();
            (
                "Check a draft against the vault",
                format!(
                    "Ground this draft against my Obsidian vault{scope}.\n\n\
                     For each claim in it, call search (and find_similar with the claim as \
                     `query`) to find notes that support or contradict it, and read the \
                     best matches with read_note. Then return the draft with a [[wikilink]] \
                     citation after each supported claim, and a list of the claims the vault \
                     contradicts or has nothing on.\n\n\
                     Draft:\n\n{draft}"
                ),
            )
        }
        "ingest_source" => {
            let source = required("source")?;
            let focus = argument("focus")
                .map(|focus| format!(" Emphasize {focus}."))
                .unwrap_or_default();
            (
                "Work a source into the knowledge base",
                format!(
                    "Ingest the source `{source}` into this vault's knowledge base.{focus}\n\n\
                     1. Call get_vault_context if you haven't in this conversation, and follow \
                     the vault's conventions note for page types, folders, frontmatter and \
                     names. Where it says nothing, do as the existing pages do.\n\
                     2. Read the source with read_note. Tell me its key points in a few lines, \
                     then carry on unless I have asked to review first.\n\
                     3. Find the pages it touches. Call search for each person, organization, \
                     concept and claim the source covers, and read the pages that exist with \
                     read_note, keeping each hash.\n\
                     4. Make the changes together, with batch_execute, so the vault never \
                     holds half an ingest:\n\
                     - a summary page for the source;\n\
                     - each existing page the source adds to, updated. Where the source \
                     contradicts a page, keep both claims and say which source says which;\n\
                     - a new page for each important entity or concept that has none.\n\
                     Cite the source on every page you touch, with a link to it, and in the \
                     page's `sources` frontmatter when the vault's pages have one. Give each \
                     new page a one-sentence `description`. Link pages to each other with \
                     [[wikilinks]]. Never change the source itself.\n\
                     5. Add the new pages to the index that lists their folder, each with its \
                     one-line description, and add an entry to the log saying what was \
                     ingested and which pages changed, in the form the log already uses.\n\
                     6. Call validate_vault for each page you created or changed, and fix what \
                     it reports.\n\n\
                     Finish with the pages you created, the pages you changed, and every \
                     contradiction you found."
                ),
            )
        }
        "ask_vault" => {
            let question = required("question")?;
            let filing = match argument("file_as") {
                Some(path) => format!(
                    "4. File the answer: write it to `{path}` with write_note, with a \
                     one-sentence `description` and links to the pages it draws on, add it to \
                     the index that lists its folder, and add an entry to the log."
                ),
                None => "4. If the answer is worth keeping (a comparison, an analysis, a \
                         connection between pages that no page states), say so and offer to \
                         file it as a page."
                    .to_string(),
            };
            (
                "Answer a question from the vault",
                format!(
                    "Answer this question from the vault's pages:\n\n{question}\n\n\
                     1. If the vault has an index.md, read it first to find the pages that \
                     bear on the question. Then call search for what the index doesn't cover.\n\
                     2. Read those pages with read_note, and follow their links (get_links) \
                     where the answer leads.\n\
                     3. Answer with a [[wikilink]] after each claim to the page it comes from. \
                     Say plainly what the vault doesn't cover and where its pages disagree; \
                     don't fill a gap from memory without marking it as yours.\n\
                     {filing}"
                ),
            )
        }
        "lint_vault" => (
            "Health-check the knowledge base",
            "Health-check this vault's knowledge base.\n\n\
             1. Call validate_vault and work through every page of results \
             (meta.pagination.next_offset). It lists, most serious first, frontmatter that \
             can't be read, links to pages, headings and blocks that don't exist, pages that \
             are stale or older than a source they cite, sources that are missing or that no \
             page cites yet, deprecated pages still linked to, notes missing from their \
             folder's index, notes nothing links to, and notes named in plain text without a \
             link.\n\
             2. Fix what is mechanical yourself, with edit_note and each note's hash from \
             read_note: repoint a broken link at the page that was clearly meant, make an \
             unlinked mention a link, add a missing page to its index, link an orphan from \
             the page that should mention it.\n\
             3. Then look for what no tool can see. Read the pages that share a subject \
             (search, and search with `related_to`) and note where two pages contradict each \
             other and where a newer source supersedes an older claim. The missing pages \
             validate_vault lists with the most links are the concepts most worth a page.\n\
             4. Don't delete a page or rewrite its claims on your own judgment.\n\n\
             Report what you fixed; each contradiction and stale claim, with both pages \
             cited; the pages worth creating; and the questions or sources worth looking \
             into next. Then add an entry to the log."
                .to_string(),
        ),
        "start_knowledge_base" => {
            let topic = argument("topic")
                .map(|topic| format!(" about {topic}"))
                .unwrap_or_default();
            (
                "Set up a knowledge base an agent maintains",
                format!(
                    "Set this vault up as a knowledge base{topic} that you maintain for me.\n\n\
                     1. Call get_vault_context and explain_vault to see what is here. Leave \
                     the notes that exist where they are.\n\
                     2. Propose the layout, and create it when I agree:\n\
                     - `raw/` for sources, kept exactly as they were captured. I add to it; \
                     you read from it and never change it;\n\
                     - folders for the pages you write, such as `sources/` for a summary of \
                     each source, `entities/` and `concepts/`;\n\
                     - `index.md` at the root, a catalog of every page as a link with a \
                     one-line description, by category;\n\
                     - `log.md`, newest first, a `## YYYY-MM-DD` heading per day and one \
                     bullet for each ingest, question answered and lint pass;\n\
                     - `AGENTS.md`, the conventions note: what each folder holds, the \
                     frontmatter every page carries (`type`, `description`, `sources`), how \
                     pages are named and linked, and the routines for ingesting a source, \
                     answering a question and linting. Once the vault has a \
                     `.turbovault.yaml` (step 3), get_vault_context returns it to every agent \
                     that connects, so write it for a reader who knows nothing else about this \
                     vault. After that only I can change it, so draft it with care.\n\
                     3. Tell me how to make `raw/` immutable: I create a file named \
                     `.turbovault.yaml` in the vault's folder containing the lines \
                     `immutable: raw` and `conventions: AGENTS.md`. You can't create it \
                     yourself, by design: the vault's owner sets its rules.\n\n\
                     Then tell me how to use it: I put a source in `raw/` and ask you to \
                     ingest it."
                ),
            )
        }
        _ => return Err(McpError::invalid_params(format!("unknown prompt: {name}"))),
    };
    Ok(GetPromptResult::new(vec![PromptMessage::user_text(text)]).with_description(description))
}

/// The most values one completion answer carries (the spec's limit).
const MAX_COMPLETION_VALUES: usize = 100;

/// `values` matching `prefix` case-insensitively, at most the spec's limit,
/// and how many matched in all.
fn complete_from(values: &[&str], prefix: &str) -> (Vec<String>, usize) {
    let prefix = prefix.to_lowercase();
    let matched: Vec<String> = values
        .iter()
        .filter(|value| value.to_lowercase().starts_with(&prefix))
        .map(|value| (*value).to_string())
        .collect();
    let total = matched.len();
    (
        matched.into_iter().take(MAX_COMPLETION_VALUES).collect(),
        total,
    )
}

/// A `completion/complete` result.
fn completion((values, total): (Vec<String>, usize)) -> CompleteResult {
    let has_more = total > values.len();
    CompleteResult::new(values)
        .with_total(u32::try_from(total).unwrap_or(u32::MAX))
        .with_has_more(has_more)
}

impl super::CoreToolHandler {
    /// Complete an argument of one of the vault's own prompts or of the note
    /// resource template. `None` when the reference is someone else's (a
    /// plugin's), so the caller can route it on.
    pub(super) async fn complete_core(
        &self,
        params: &CompleteParams,
    ) -> Option<McpResult<CompleteResult>> {
        let name = params.argument.name.as_str();
        let value = params.argument.value.as_str();
        match &params.reference {
            CompletionReference::Prompt { name: prompt, .. } => {
                if !is_core_prompt(prompt) {
                    return None;
                }
                Some(Ok(completion(
                    self.complete_prompt_argument(name, value).await,
                )))
            }
            CompletionReference::ResourceTemplate { uri, .. } => {
                if uri != super::note_resources::NOTE_URI_TEMPLATE || !self.serves_note_resources()
                {
                    return None;
                }
                let vault = params.context_arguments.get("vault").cloned();
                Some(Ok(completion(
                    self.complete_note_variable(name, value, vault).await,
                )))
            }
            _ => None,
        }
    }

    async fn complete_prompt_argument(&self, name: &str, value: &str) -> (Vec<String>, usize) {
        match name {
            "period" => complete_from(PERIODS, value),
            "focus" => complete_from(FOCUSES, value),
            "path" | "note" | "source" | "file_as" | "folder" => {
                let Ok(vault) = self.get_active_vault_name().await else {
                    return (Vec::new(), 0);
                };
                // Activating the vault publishes its notes to the hub.
                if self.get_active_vault_manager().await.is_err() {
                    return (Vec::new(), 0);
                }
                if name == "folder" {
                    self.resource_hub
                        .complete_folder(&vault, value, MAX_COMPLETION_VALUES)
                } else {
                    self.resource_hub
                        .complete_path(&vault, value, MAX_COMPLETION_VALUES)
                }
            }
            _ => (Vec::new(), 0),
        }
    }

    async fn complete_note_variable(
        &self,
        name: &str,
        value: &str,
        vault: Option<String>,
    ) -> (Vec<String>, usize) {
        match name {
            "vault" => {
                let names: Vec<String> = self
                    .multi_vault_mgr
                    .list_vaults()
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .map(|vault| vault.name)
                    .collect();
                let names: Vec<&str> = names.iter().map(String::as_str).collect();
                complete_from(&names, value)
            }
            "path" => {
                let vault = match vault {
                    Some(vault) => vault,
                    None => match self.get_active_vault_name().await {
                        Ok(vault) => vault,
                        Err(_) => return (Vec::new(), 0),
                    },
                };
                if self.manager_for_vault(&vault).await.is_err() {
                    return (Vec::new(), 0);
                }
                self.resource_hub
                    .complete_path(&vault, value, MAX_COMPLETION_VALUES)
            }
            _ => (Vec::new(), 0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// `arguments`, a JSON object of strings, as prompt arguments.
    fn args(arguments: Value) -> BTreeMap<String, String> {
        serde_json::from_value(arguments).unwrap()
    }

    /// The text of a prompt's first message.
    fn first_text(result: &GetPromptResult) -> String {
        match &result.messages[0].content {
            turbomcp::neutral::Content::Text { text, .. } => text.clone(),
            other => panic!("not text: {other:?}"),
        }
    }

    #[test]
    fn every_prompt_builds_and_names_only_real_arguments() {
        for prompt in prompts() {
            assert!(is_core_prompt(&prompt.name), "{}", prompt.name);
            assert!(prompt.title.is_some(), "{}", prompt.name);
            let mut arguments = BTreeMap::new();
            for argument in prompt.arguments {
                let value = match argument.name.as_str() {
                    "period" => "weekly",
                    "focus" => "links",
                    _ => "projects/Plan.md",
                };
                arguments.insert(argument.name, value.to_string());
            }
            let text = first_text(&get(&prompt.name, &arguments).unwrap());
            assert!(!text.is_empty(), "{}", prompt.name);
            assert!(!text.contains('\u{2014}'), "{}: no em-dashes", prompt.name);
        }
    }

    #[test]
    fn missing_and_invalid_arguments_are_invalid_params() {
        assert!(get("summarize_note", &BTreeMap::new()).is_err());
        assert!(get("review_period", &args(json!({"period": "hourly"}))).is_err());
        assert!(get("triage_vault", &BTreeMap::new()).is_ok());
        assert!(get("nope", &BTreeMap::new()).is_err());
        assert!(get("ingest_source", &BTreeMap::new()).is_err());
        assert!(get("ask_vault", &BTreeMap::new()).is_err());
        assert!(get("lint_vault", &BTreeMap::new()).is_ok());
        assert!(get("start_knowledge_base", &BTreeMap::new()).is_ok());
    }

    fn text_of(name: &str, arguments: Value) -> String {
        first_text(&get(name, &args(arguments)).unwrap())
    }

    #[test]
    fn the_knowledge_base_prompts_carry_their_arguments() {
        let ingest = text_of(
            "ingest_source",
            json!({"source": "raw/Report.md", "focus": "the cost figures"}),
        );
        assert!(ingest.contains("`raw/Report.md`") && ingest.contains("the cost figures"));
        assert!(ingest.contains("Never change the source itself"));

        let filed = text_of(
            "ask_vault",
            json!({"question": "Who built it?", "file_as": "analyses/Builders.md"}),
        );
        assert!(filed.contains("Who built it?") && filed.contains("`analyses/Builders.md`"));
        let unfiled = text_of("ask_vault", json!({"question": "Who built it?"}));
        assert!(unfiled.contains("offer to"), "{unfiled}");

        let start = text_of("start_knowledge_base", json!({"topic": "battery storage"}));
        assert!(start.contains("about battery storage") && start.contains("immutable: raw"));
    }

    /// A prompt is followed by a model that can call only the tools its
    /// client was shown, so a prompt must not send it to one that the
    /// default list leaves out.
    #[test]
    fn the_knowledge_base_prompts_name_only_listed_tools() {
        for name in [
            "ingest_source",
            "ask_vault",
            "lint_vault",
            "start_knowledge_base",
        ] {
            let text = text_of(
                name,
                json!({"source": "raw/a.md", "question": "q", "file_as": "x.md"}),
            );
            for tool in crate::tool_visibility::ADVANCED_TOOLS {
                assert!(
                    !text.contains(tool),
                    "{name} names the unlisted tool {tool}"
                );
            }
        }
    }
}
