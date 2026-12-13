//! Slate: a fast, simple text editor that handles huge files. The engine (`core`) and the syntax coloring
//! (`highlight`) are shared; each platform has its own window: `ui` on Windows (Win32 and Direct2D), `gtk` on Linux.

pub mod cli;
pub mod convert;
pub mod core;
pub mod edit;
pub mod editorconfig;
pub mod highlight;
pub mod links;
pub mod print;
pub mod settings;
pub mod shortcuts;
pub mod spell;
pub mod split;
pub mod structure;
pub mod theme;
#[cfg(test)]
mod fuzz;

/// THIRD-PARTY-NOTICES.md (in the Linux packages too) names each library's version as Cargo.lock has it: a crate
/// updated without its line there fails here (serde_json, regex and pin-project-lite once went out stale).
#[cfg(test)]
mod notices {
    #[test]
    fn the_notices_name_the_versions_locked() {
        let lock = include_str!("../Cargo.lock").replace('\r', "");
        let locked = |name: &str, version: &str| {
            let entry = format!("name = \"{name}\"\nversion = \"{version}\"\n");
            lock.split("[[package]]").any(|p| p.contains(&entry))
        };
        let mut checked = 0;
        for row in include_str!("../THIRD-PARTY-NOTICES.md").lines() {
            let cells: Vec<&str> = row.trim().trim_matches('|').split('|').map(str::trim).collect();
            let versions: Vec<&str> = cells.get(1).map_or(vec![], |c| c.split(", ").collect());
            if versions.is_empty() || !versions.iter().all(|v| v.split('.').all(|n| n.parse::<u32>().is_ok())) {
                continue;
            }
            // ("gtk4, gdk4, gsk4 (and their -sys crates)": the crates named)
            let names: Vec<&str> = cells[0].split(" (").next().unwrap_or("").split(", ").collect();
            for (k, name) in names.iter().enumerate() {
                let version = if versions.len() == names.len() { versions[k] } else { versions[0] };
                assert!(locked(name, version), "THIRD-PARTY-NOTICES.md: {name} {version} isn't what Cargo.lock has");
                checked += 1;
            }
        }
        assert!(checked > 30, "only {checked} crates read from the notices");
    }
}
#[cfg(target_os = "linux")]
pub mod gtk;
#[cfg(windows)]
pub mod ui;
