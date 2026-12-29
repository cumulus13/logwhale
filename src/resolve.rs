//! Make `logwhale -f NAME` work from any directory.
//!
//! `docker compose logs` needs a compose file in the current directory or a
//! parent. Running containers carry their project and service as labels, so a
//! name can be resolved without the file (`docker compose -p PROJECT logs`).

use crate::follow::{capture, Plan, Targets};
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub name: String,
    pub project: String,
    pub service: String,
}

#[derive(Debug, PartialEq)]
pub enum Resolution {
    /// Run this command instead, and tell the user why.
    Use(Vec<String>, String),
    /// Nothing matches (yet).
    Missing(String),
    /// Several things match; the user has to choose.
    Ambiguous(String),
}

/// Every container known to the engine.
pub fn containers(engine: &[String]) -> Result<Vec<Row>, String> {
    let format = concat!(
        "{{.Names}}|",
        r#"{{.Label "com.docker.compose.project"}}|"#,
        r#"{{.Label "com.docker.compose.service"}}"#
    );
    let out = capture(engine, &["ps", "-a", "--format", format])?;
    Ok(out
        .lines()
        .filter_map(|line| {
            let mut f = line.trim().split('|');
            Some(Row {
                name: f.next()?.into(),
                project: f.next()?.into(),
                service: f.next()?.into(),
            })
        })
        .collect())
}

/// The error from `compose` that a name lookup can solve, if this is one.
/// `None` when the command already works or the user chose a project or file.
pub fn needed(plan: &Plan) -> Option<String> {
    let Targets::Compose(prefix) = &plan.targets else {
        return None;
    };
    let chosen = prefix.iter().any(|a| {
        [
            "-f",
            "--file",
            "-p",
            "--project-name",
            "--project-directory",
        ]
        .iter()
        .any(|o| a == o || a.strip_prefix(o).is_some_and(|r| r.starts_with('=')))
    });
    if chosen
        || std::env::var_os("COMPOSE_FILE").is_some()
        || std::env::var_os("COMPOSE_PROJECT_NAME").is_some()
    {
        return None;
    }
    let mut extra = vec!["ps", "-a", "-q"];
    extra.extend(plan.logs.targets.iter().map(String::as_str));
    let error = capture(prefix, &extra).err()?;
    let lower = error.to_ascii_lowercase();
    (lower.contains("no configuration file") || lower.contains("no such service")).then_some(error)
}

fn list(items: &BTreeSet<&str>) -> String {
    if items.is_empty() {
        "(none)".into()
    } else {
        items.iter().copied().collect::<Vec<_>>().join(", ")
    }
}

/// Insert `-p project` before `logs` and drop `used` from the names after it.
fn with_project(plan: &Plan, argv: &[String], project: &str, used: Option<&str>) -> Vec<String> {
    let Targets::Compose(prefix) = &plan.targets else {
        return argv.to_vec();
    };
    let mut rest = argv[prefix.len()..].to_vec();
    if let Some(name) = used {
        if let Some(i) = rest.iter().rposition(|a| a == name) {
            rest.remove(i);
        }
    }
    let mut out = prefix.clone();
    out.extend(["-p".to_string(), project.to_string()]);
    out.extend(rest);
    out
}

pub fn resolve(plan: &Plan, argv: &[String], rows: &[Row]) -> Resolution {
    let projects: BTreeSet<&str> = rows
        .iter()
        .map(|r| r.project.as_str())
        .filter(|p| !p.is_empty())
        .collect();
    let choose = |found: &BTreeSet<&str>, what: &str| {
        let commands: Vec<String> = found
            .iter()
            .map(|p| format!("  logwhale -p {p} -f {what}"))
            .collect();
        Resolution::Ambiguous(format!(
            "several compose projects match, pick one:\n{}",
            commands.join("\n")
        ))
    };
    let targets = &plan.logs.targets;
    let Some(first) = targets.first() else {
        return match projects.iter().next() {
            Some(p) if projects.len() == 1 => Resolution::Use(
                with_project(plan, argv, p, None),
                format!("using the only project '{p}'"),
            ),
            Some(_) => choose(&projects, ""),
            None => Resolution::Missing("no compose containers exist".into()),
        };
    };
    if let Some(p) = projects.iter().find(|p| p.eq_ignore_ascii_case(first)) {
        let note = format!("'{first}' is compose project '{p}'");
        return Resolution::Use(with_project(plan, argv, p, Some(first)), note);
    }
    // Projects that contain every requested service.
    let owners: BTreeSet<&str> = projects
        .iter()
        .copied()
        .filter(|p| {
            targets
                .iter()
                .all(|t| rows.iter().any(|r| r.project == *p && r.service == *t))
        })
        .collect();
    if owners.len() > 1 {
        return choose(&owners, &targets.join(" "));
    }
    if let Some(p) = owners.iter().next() {
        let note = format!("'{}' found in compose project '{p}'", targets.join(" "));
        return Resolution::Use(with_project(plan, argv, p, None), note);
    }
    if let [name] = targets.as_slice() {
        if let Some(row) = rows.iter().find(|r| r.name == *name) {
            let mut out = plan.engine.clone();
            out.push("logs".into());
            for (on, flag) in [
                (plan.logs.follow, "--follow"),
                (plan.logs.timestamps, "--timestamps"),
            ] {
                if on {
                    out.push(flag.into());
                }
            }
            for (flag, value) in [("--tail", &plan.logs.tail), ("--since", &plan.logs.since)] {
                if let Some(v) = value {
                    out.extend([flag.to_string(), v.clone()]);
                }
            }
            out.push(row.name.clone());
            return Resolution::Use(out, format!("'{name}' is a container"));
        }
    }
    let needle = first.to_ascii_lowercase();
    let similar: BTreeSet<&str> = rows
        .iter()
        .flat_map(|r| [r.project.as_str(), r.service.as_str(), r.name.as_str()])
        .filter(|n| !n.is_empty() && n.to_ascii_lowercase().contains(&needle))
        .collect();
    let services: BTreeSet<&str> = rows
        .iter()
        .map(|r| r.service.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    let mut message = format!("no project, service or container named '{first}'");
    if !similar.is_empty() {
        message.push_str(&format!("\n  similar:  {}", list(&similar)));
    }
    message.push_str(&format!(
        "\n  projects: {}\n  services: {}",
        list(&projects),
        list(&services)
    ));
    Resolution::Missing(message)
}
