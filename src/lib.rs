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

/// Both test modes' `make:<file>|json|<MB>` and `make:<file>|log|<MB>`: a big file of made-up text for the speed check
/// (a one-line minified JSON array of orders, a ✓ in some of their notes; or a log, a line per request).
pub fn test_file(kind: &str, mb: usize) -> Vec<u8> {
    use std::io::Write;
    let target = mb << 20;
    let mut out = Vec::with_capacity(target + 256);
    let mut i = 0u64;
    let pick = |i: u64, of: &[&'static str]| of[(i % of.len() as u64) as usize];
    if kind == "json" || kind == "json-ascii" {
        // (`json-ascii`: no ✓, so every row of it is plain ASCII: the rows laid out only where they show)
        let twice = if kind == "json" { "ring twice \u{2713}" } else { "ring twice" };
        out.push(b'[');
        while out.len() < target {
            let sep = if i == 0 { "" } else { "," };
            let note = if i.is_multiple_of(7) { twice } else { "leave at the door" };
            let status = pick(i, &["paid", "shipped", "refunded"]);
            let _ = write!(out, r#"{sep}{{"id":{i},"customer":"Customer {}","status":"{status}","price":{}.{:02},"note":"{note}"}}"#, i % 9973, i % 500, i % 100);
            i += 1;
        }
        out.push(b']');
    } else {
        while out.len() < target {
            let level = pick(i, &["INFO", "WARN", "INFO", "ERROR"]);
            let _ = writeln!(out, "2026-12-13 12:{:02}:{:02} {level} request {i} took {} ms", (i / 60) % 60, i % 60, i % 997);
            i += 1;
        }
    }
    out
}

/// This Slate's version as people see it: a beta (a patch number of 90 and up is beta N of the next minor version, as
/// the Windows updater's `Version::is_beta` has it) says so: "0.24.0 beta 1 (0.23.91)".
pub fn version_label() -> String {
    let v = env!("CARGO_PKG_VERSION");
    let n: Vec<u32> = v.split('.').map_while(|p| p.parse().ok()).collect();
    match n[..] {
        [a, b, c] if c >= 90 => format!("{a}.{}.0 beta {} ({v})", b + 1, c - 90),
        _ => v.to_string(),
    }
}

/// Both test modes' `t:<label>|<ms>`: the label, and how long the step since the last mark may take (CI's speed check:
/// tests/speed.txt, tests/speed-linux.txt).
pub fn budget_of(arg: &str) -> (&str, Option<f64>) {
    match arg.rsplit_once('|').map(|(label, ms)| (label, ms.trim().parse::<f64>())) {
        Some((label, Ok(ms))) => (label, Some(ms)),
        _ => (arg, None),
    }
}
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
