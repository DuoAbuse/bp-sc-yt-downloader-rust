//! Headless CLI twin (pyw `main()` @14273 + `run_cli` @14227 +
//! `run_plan_cli` @14164): the same links through the same router as the
//! GUI's Plan button, the plan doc written to `--out`. No Tk, no
//! downloads - the plan cascade minus the GUI shell.
//!
//! Policy parity is deliberate: the flags overlay the loaded config and
//! `Policy::from_cfg` reads it exactly like the GUI, so a CLI plan is the
//! GUI plan for the same links. The pyw CLI drifted from its own GUI
//! (its policy defaulted overflow to "aac" and carried no weak_edit_sc
//! key); the config twin carries both, so the Rust CLI lands on the
//! GUI's semantics by construction.

use std::path::PathBuf;
use std::sync::mpsc;

use crate::config::Config;
use crate::links;
use crate::matcher;
use crate::plan;

const USAGE: &str = "\
bpdl --cli - headless plan twin of the GUI's Plan button

usage:
  bpdl --cli --url URL [--url URL ...] [options]

input:
  --url URL              link to resolve (repeatable; required)

output:
  --folder PATH          save-to folder (default: the config's save-to)
  --out PATH             plan doc destination (default: bp-plan-last.json
                         beside the config - the GUI's plan record)

router (default: the loaded config):
  --source-mode MODE     auto | bp_first | sc_only | bp_only
  --lane LANE            auto | my_streaming | pro_demo
  --overflow MODE        sc | aac | wait
  --auto-weak            accept pending-WEAK rows without asking
  --bp-only              Beatport only
  --dur-tol SECS         duration tolerance
  --throttle SECS        BP planning throttle
  --subfolder            per-playlist sub-folder
  --quota-flac-used N    FLAC quota used today
  --quota-aac-used N     AAC quota used today
";

/// One flag value: the next argv slot, or a usage error.
fn value(args: &[String], i: usize, flag: &str) -> Option<String> {
    match args.get(i + 1) {
        Some(v) => Some(v.clone()),
        None => {
            eprintln!("bpdl: {flag} needs a value");
            None
        }
    }
}

pub fn run(args: &[String]) -> i32 {
    let mut urls: Vec<String> = Vec::new();
    let mut folder: Option<String> = None;
    let mut out: Option<PathBuf> = None;
    let mut source_mode: Option<String> = None;
    let mut lane: Option<String> = None;
    let mut overflow: Option<String> = None;
    let mut auto_weak = false;
    let mut bp_only = false;
    let mut subfolder = false;
    let mut dur_tol: Option<f64> = None;
    let mut throttle: Option<f64> = None;
    let mut q_flac: Option<i64> = None;
    let mut q_aac: Option<i64> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--cli" | "--plan" => {}
            "--url" => match value(args, i, "--url") {
                Some(v) => {
                    urls.push(v);
                    i += 1;
                }
                None => return 2,
            },
            "--folder" => match value(args, i, "--folder") {
                Some(v) => {
                    folder = Some(v);
                    i += 1;
                }
                None => return 2,
            },
            "--out" => match value(args, i, "--out") {
                Some(v) => {
                    out = Some(PathBuf::from(v));
                    i += 1;
                }
                None => return 2,
            },
            "--source-mode" => match value(args, i, "--source-mode") {
                Some(v) => {
                    source_mode = Some(v);
                    i += 1;
                }
                None => return 2,
            },
            "--lane" => match value(args, i, "--lane") {
                Some(v) => {
                    lane = Some(v);
                    i += 1;
                }
                None => return 2,
            },
            "--overflow" => match value(args, i, "--overflow") {
                Some(v) => {
                    overflow = Some(v);
                    i += 1;
                }
                None => return 2,
            },
            "--dur-tol" => match value(args, i, "--dur-tol") {
                Some(v) => match v.parse() {
                    Ok(n) => {
                        dur_tol = Some(n);
                        i += 1;
                    }
                    Err(_) => {
                        eprintln!("bpdl: --dur-tol wants a number, got \"{v}\"");
                        return 2;
                    }
                },
                None => return 2,
            },
            "--throttle" => match value(args, i, "--throttle") {
                Some(v) => match v.parse() {
                    Ok(n) => {
                        throttle = Some(n);
                        i += 1;
                    }
                    Err(_) => {
                        eprintln!("bpdl: --throttle wants a number, got \"{v}\"");
                        return 2;
                    }
                },
                None => return 2,
            },
            "--quota-flac-used" => match value(args, i, "--quota-flac-used") {
                Some(v) => match v.parse() {
                    Ok(n) => {
                        q_flac = Some(n);
                        i += 1;
                    }
                    Err(_) => {
                        eprintln!("bpdl: --quota-flac-used wants a number, got \"{v}\"");
                        return 2;
                    }
                },
                None => return 2,
            },
            "--quota-aac-used" => match value(args, i, "--quota-aac-used") {
                Some(v) => match v.parse() {
                    Ok(n) => {
                        q_aac = Some(n);
                        i += 1;
                    }
                    Err(_) => {
                        eprintln!("bpdl: --quota-aac-used wants a number, got \"{v}\"");
                        return 2;
                    }
                },
                None => return 2,
            },
            "--auto-weak" => auto_weak = true,
            "--bp-only" => bp_only = true,
            "--subfolder" => subfolder = true,
            "--help" | "-h" => {
                print!("{USAGE}");
                return 0;
            }
            other => {
                eprintln!("bpdl: unknown flag \"{other}\"");
                eprint!("{USAGE}");
                return 2;
            }
        }
        i += 1;
    }

    if urls.is_empty() {
        eprintln!("bpdl: --url is required (repeatable for multiple links)");
        eprint!("{USAGE}");
        return 2;
    }

    // ---- config + flag overlay (pyw run_plan_cli's cfg build). The day
    // rolls at load; the quota flags stamp the base afterwards.
    let mut cfg = Config::load();
    if let Some(f) = folder {
        cfg.save_to = f;
    }
    if let Some(m) = source_mode {
        cfg.source_mode = m;
    }
    if let Some(l) = lane {
        cfg.lane = l;
    }
    if let Some(o) = overflow {
        cfg.overflow = o;
    }
    if auto_weak {
        cfg.auto_confirm_weak = true;
    }
    if bp_only {
        cfg.beatport_only = true;
    }
    if subfolder {
        cfg.subfolder_per_playlist = true;
    }
    if let Some(n) = dur_tol {
        cfg.duration_tol_s = n;
    }
    if let Some(n) = throttle {
        cfg.bp_throttle_s = n;
    }
    if let Some(n) = q_flac {
        cfg.bp_quota.flac = n;
    }
    if let Some(n) = q_aac {
        cfg.bp_quota.aac = n;
    }

    // ---- the links through the GUI's own worker
    let parsed = links::parse_urls(&urls.join("\n"));
    if parsed.is_empty() {
        eprintln!("bpdl: --plan: no links parsed from the given URLs");
        return 2;
    }
    println!("[cli] {} link(s) - routing", parsed.len());
    let (tx, rx) = mpsc::channel();
    matcher::run_batch(&cfg, parsed, tx);
    let batch = match rx.recv() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("bpdl: router thread: {e}");
            return 1;
        }
    };
    for (tag, msg) in &batch.events {
        println!("[{tag}] {msg}");
    }

    // ---- the doc record (pyw: the GUI writes bp-plan-last.json, the CLI
    // writes --out; the default lands on the GUI's record so the app sees
    // the CLI plan)
    let out = out.unwrap_or_else(plan::doc_path);
    match batch.plan.doc.as_ref() {
        Some(doc) => match doc.dump(&out) {
            Ok(()) => {
                println!(
                    "[cli] --plan: {} rows -> {}",
                    batch.plan.rows.len(),
                    out.display()
                );
                0
            }
            Err(e) => {
                eprintln!("bpdl: plan doc: {e}");
                1
            }
        },
        None => {
            eprintln!("bpdl: plan doc missing");
            1
        }
    }
}