//! A `.base` file is vault content, and `query_base` evaluates it, so what
//! one costs has to be bounded: nesting that would overflow the stack (which
//! ends the whole server, not just the call) is refused, and so is a query
//! that asks for more work than one query may do.
//!
//! The nesting cases run in a child process on the 2 MiB stack the server's
//! worker threads have, so a regression fails the test instead of aborting
//! the test run.

use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use turbovault_core::{ConfigProfile, VaultConfig};
use turbovault_tools::bases::query_base;
use turbovault_vault::VaultManager;

async fn vault(files: &[(&str, &str)]) -> (TempDir, Arc<VaultManager>) {
    let dir = TempDir::new().unwrap();
    for (name, content) in files {
        std::fs::write(dir.path().join(name), content).unwrap();
    }
    let mut config = ConfigProfile::Development.create_config();
    config.vaults = vec![VaultConfig::builder("v", dir.path()).build().unwrap()];
    let manager = Arc::new(VaultManager::new(config).unwrap());
    manager.initialize().await.unwrap();
    (dir, manager)
}

fn now() -> chrono::NaiveDateTime {
    chrono::NaiveDate::from_ymd_opt(2026, 11, 29)
        .unwrap()
        .and_hms_opt(12, 0, 0)
        .unwrap()
}

/// The text of the `.base` file for one nesting case.
fn nested_base(shape: &str, depth: usize) -> String {
    match shape {
        "parens" => format!("filters: '{}1{}'\n", "(".repeat(depth), ")".repeat(depth)),
        "not" => format!("filters: '{}true'\n", "!".repeat(depth)),
        "sum" => format!("filters: '1{}'\n", " + 1".repeat(depth)),
        "members" => format!("filters: 'file{}'\n", ".name".repeat(depth)),
        "calls" => format!(
            "filters: '{}1{}'\n",
            "list(".repeat(depth),
            ")".repeat(depth)
        ),
        _ => {
            let mut yaml = String::from("formulas:\n");
            for i in 0..depth {
                let next = i + 1;
                let formula = if shape == "formula_calls" {
                    // Through a function, a method, a lambda and an index.
                    format!("if(true, list(formula.f{next}).map(value)[0], 0)")
                } else {
                    format!("formula.f{next} + 1")
                };
                yaml.push_str(&format!("  f{i}: '{formula}'\n"));
            }
            yaml.push_str(&format!(
                "  f{depth}: '1'\nviews:\n  - type: table\n    name: T\n    order: [formula.f0]\n"
            ));
            yaml
        }
    }
}

/// Runs in the child only: one `query_base` on a tokio worker thread, whose
/// stack is the 2 MiB the server's workers have. Prints what it returned.
#[test]
fn child() {
    let (Ok(shape), Ok(depth)) = (
        std::env::var("BASES_LIMITS_SHAPE"),
        std::env::var("BASES_LIMITS_DEPTH"),
    ) else {
        return;
    };
    let base = nested_base(&shape, depth.parse().unwrap());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let outcome = runtime.block_on(async {
        let (_dir, manager) = vault(&[("A.md", "# A\n"), ("Deep.base", &base)]).await;
        tokio::spawn(async move {
            query_base(&manager, "Deep.base", None, now())
                .await
                .map(|result| (result.rows.len(), result.warnings))
        })
        .await
        .unwrap()
    });
    println!("OUTCOME {outcome:?}");
}

/// What the child said `query_base` returned, failing if the child died.
fn query_in_child(shape: &str, depth: usize) -> String {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child", "--nocapture", "--test-threads=1"])
        .env("BASES_LIMITS_SHAPE", shape)
        .env("BASES_LIMITS_DEPTH", depth.to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{shape} x {depth}: the child died ({:?}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .split("OUTCOME ")
        .nth(1)
        .map(|rest| rest.lines().next().unwrap_or_default().to_string())
        .expect("the child reported an outcome")
}

#[test]
fn deep_nesting_is_refused_with_the_limit_named() {
    for shape in ["parens", "not", "sum", "members", "calls"] {
        for depth in [250, 20_000] {
            let outcome = query_in_child(shape, depth);
            assert!(
                outcome.starts_with("Err(") && outcome.contains("levels deep"),
                "{shape} x {depth}: {outcome}"
            );
        }
    }
}

#[test]
fn ordinary_nesting_still_evaluates() {
    for shape in [
        "parens",
        "not",
        "sum",
        "members",
        "calls",
        "formulas",
        "formula_calls",
    ] {
        let outcome = query_in_child(shape, 20);
        assert!(outcome.starts_with("Ok("), "{shape} x 20: {outcome}");
    }
}

#[test]
fn a_chain_of_formulas_is_refused_past_the_limit() {
    for shape in ["formulas", "formula_calls"] {
        for depth in [250, 2_000] {
            let outcome = query_in_child(shape, depth);
            // The note's row reports the failure; the process lives.
            assert!(
                outcome.contains("levels deep"),
                "{shape} x {depth}: {outcome}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_query_that_asks_for_too_much_work_is_refused() {
    let (dir, manager) = vault(&[("A.md", "# A\n")]).await;
    let costly = [
        // Two nested maps: nine million evaluations for one note.
        "'\"x\".repeat(3000).split(\"\").map(\"x\".repeat(3000).split(\"\").map(1).length).length'",
        // Chained repeats: 100 MB of text from a 40-character formula.
        "'\"x\".repeat(10000).repeat(10000).length'",
        // Text that doubles with every item.
        "'\"x\".repeat(100).split(\"\").reduce(acc + acc, \"x\").length'",
        // A list compared with itself.
        "'\"x\".repeat(10000).split(\"\").map(index).unique().length'",
    ];
    for formula in costly {
        let base =
            format!("formulas:\n  f: {formula}\nviews:\n  - type: table\n    order: [formula.f]\n");
        std::fs::write(dir.path().join("Cost.base"), &base).unwrap();
        let started = Instant::now();
        let outcome = query_base(&manager, "Cost.base", None, now()).await;
        let took = started.elapsed();
        assert!(took < Duration::from_secs(30), "{formula}: {took:?}");
        let refused = match &outcome {
            Err(error) => error.to_string(),
            Ok(result) => result.warnings.join("\n"),
        };
        assert!(
            refused.contains("steps") || refused.contains("-byte limit"),
            "{formula}: {outcome:?}"
        );
    }

    // Ordinary work is untouched.
    std::fs::write(
        dir.path().join("Fine.base"),
        "formulas:\n  f: '\"ab\".repeat(3).split(\"\").map(value + index).join(\"-\")'\n\
         views:\n  - type: table\n    order: [formula.f]\n",
    )
    .unwrap();
    let result = query_base(&manager, "Fine.base", None, now())
        .await
        .unwrap();
    assert_eq!(result.rows[0].values["formula.f"], "a0-b1-a2-b3-a4-b5");
}

#[tokio::test]
async fn a_base_file_gets_the_bounds_frontmatter_has() {
    let (dir, manager) = vault(&[("A.md", "# A\n")]).await;
    std::fs::write(
        dir.path().join("Deep.base"),
        format!("filters: {}", "[".repeat(32_000)),
    )
    .unwrap();
    let started = Instant::now();
    let error = query_base(&manager, "Deep.base", None, now())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("levels deep"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(2));
}
