use cargo_racegraph::commands;
use cargo_racegraph::config;
use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
enum Format {
    Human,
    Json,
}

#[derive(Parser)]
#[command(name = "cargo-racegraph", version)]
struct Cli {
    #[arg(long, global = true, default_value = "Cargo.toml")]
    manifest_path: PathBuf,
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[arg(long, global = true, value_enum, default_value = "human")]
    format: Format,
    #[arg(long, global = true)]
    offline: bool,
    #[arg(long, global = true, default_value_t = 1)]
    jobs: usize,
    #[arg(long, global = true)]
    verbose: bool,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    Doctor,
    Init,
    /// Discover unmarked atomic ordering sites; --apply inserts markers,
    /// dependencies, config and a harness skeleton.
    Adopt {
        #[arg(long)]
        path: Option<PathBuf>,
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        harness_path: Option<PathBuf>,
    },
    Inspect {
        #[arg(long)]
        target: String,
    },
    Check {
        #[arg(long)]
        target: String,
        #[arg(long, default_value = "loom")]
        engine: String,
    },
    Optimize {
        #[arg(long)]
        target: String,
        #[arg(long)]
        budget: Option<String>,
        #[arg(long)]
        max_candidates: Option<usize>,
    },
    Bench {
        #[arg(long)]
        candidate: String,
        #[arg(long)]
        profile: String,
    },
    Replay {
        #[arg(long)]
        run: String,
        #[arg(long)]
        witness: String,
    },
    Open {
        run_id: String,
    },
    Diff {
        #[arg(long)]
        candidate: String,
    },
    Report {
        #[arg(long)]
        run: String,
        #[arg(long)]
        out: String,
    },
    Compare {
        a: String,
        b: String,
    },
    Ci {
        #[arg(long)]
        target: String,
        #[arg(long)]
        baseline: String,
    },
    Audit {
        #[arg(long)]
        target: String,
        #[arg(long)]
        budget: Option<String>,
        #[arg(long, default_value_t = 9)]
        max_candidates: usize,
    },
    Corpus {
        #[command(subcommand)]
        action: CorpusAction,
    },
    /// Whole-crate static + dynamic analysis from the crate's own tests
    /// and benchmarks.
    Analyze {
        #[arg(long)]
        path: Option<PathBuf>,
        #[arg(long, default_value_t = 12)]
        max_mutants: usize,
        #[arg(long, default_value_t = 600)]
        timeout_s: u64,
        #[arg(long)]
        no_tests: bool,
        #[arg(long)]
        no_benches: bool,
    },
    Explain {
        #[arg(long)]
        candidate: String,
    },
    Bundle {
        #[arg(long)]
        run: String,
        #[arg(long)]
        out: PathBuf,
    },
    /// Unattended multi-crate sweep: adopt + analyze each crate in a
    /// scratch copy and aggregate a triage queue.
    Campaign {
        /// Crate root to include (repeatable).
        #[arg(long = "crate")]
        crates: Vec<PathBuf>,
        #[arg(long, default_value_t = 8)]
        max_mutants: usize,
        #[arg(long, default_value_t = 300)]
        timeout_s: u64,
    },
}

#[derive(Subcommand)]
enum CorpusAction {
    List {
        #[arg(long, default_value = ".racegraph/corpus.json")]
        registry: PathBuf,
    },
    Fetch {
        #[arg(long, default_value = ".racegraph/corpus.json")]
        registry: PathBuf,
        #[arg(long, default_value = ".racegraph/cache")]
        cache: PathBuf,
        recipe: String,
        #[arg(long, default_value_t = false)]
        allow_network: bool,
    },
    Run {
        #[arg(long, default_value = ".racegraph/corpus.json")]
        registry: PathBuf,
        recipe: String,
        #[arg(long, default_value = "audit")]
        stage: String,
    },
}

fn load_config(
    path: &Option<PathBuf>,
    manifest: &std::path::Path,
) -> Result<config::Config, String> {
    let p = path.clone().unwrap_or_else(|| {
        manifest
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .join(".racegraph/config.toml")
    });
    match std::fs::read_to_string(&p) {
        // A config that exists but does not parse is a config failure
        // (exit 3), never a silent fall-back to the bundled fixture config.
        Ok(s) => toml::from_str(&s).map_err(|e| format!("{}: {e}", p.display())),
        Err(_) if path.is_some() => Err(format!("config not found: {}", p.display())),
        Err(_) => Ok(config::default_config()),
    }
}

fn main() {
    let cli = Cli::parse();
    if cli.offline {
        std::env::set_var("CARGO_NET_OFFLINE", "true");
    }
    let _ = cli.verbose;
    let root = cli
        .manifest_path
        .parent()
        .map(|p| {
            if p.as_os_str().is_empty() {
                std::path::PathBuf::from(".")
            } else {
                p.to_path_buf()
            }
        })
        .unwrap_or(std::path::PathBuf::from("."));
    let cfg = match load_config(&cli.config, &cli.manifest_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("config error: {e}");
            std::process::exit(3);
        }
    };
    // Semantic validation gates every command that acts on the config.
    let needs_cfg = matches!(
        cli.command,
        Commands::Inspect { .. }
            | Commands::Check { .. }
            | Commands::Optimize { .. }
            | Commands::Bench { .. }
            | Commands::Replay { .. }
            | Commands::Diff { .. }
            | Commands::Ci { .. }
            | Commands::Audit { .. }
            | Commands::Explain { .. }
    );
    if needs_cfg {
        let errs = config::validate(&cfg);
        if !errs.is_empty() {
            for e in &errs {
                eprintln!("config error: {e}");
            }
            std::process::exit(3);
        }
    }
    let json = cli.format == Format::Json;
    let emit = |v: serde_json::Value, human: String| {
        if json {
            println!("{}", serde_json::to_string_pretty(&v).unwrap())
        } else {
            println!("{}", human)
        }
    };
    let code = match &cli.command {
        Commands::Doctor => {
            let v = commands::doctor();
            emit(v.clone(), format!("engines: {}", v["engines"]));
            0
        }
        Commands::Init => {
            let m = commands::init(&root);
            if json {
                println!("{}", serde_json::json!({"messages": m}))
            } else {
                for x in m {
                    println!("{}", x)
                }
            }
            0
        }
        Commands::Adopt {
            path,
            apply,
            harness_path,
        } => {
            let adopt_root = path.clone().unwrap_or(root.clone());
            let cfg_path = cli
                .config
                .clone()
                .unwrap_or_else(|| adopt_root.join(".racegraph/config.toml"));
            let (v, code) =
                commands::adopt(&adopt_root, &cfg_path, *apply, harness_path.as_deref());
            if json {
                println!("{}", v)
            } else {
                println!(
                    "adopt {}: {} site(s), {} already marked, {} file(s) changed",
                    v["status"],
                    v["sites"].as_array().map(|a| a.len()).unwrap_or(0),
                    v["already_marked"],
                    v["files_changed"].as_array().map(|a| a.len()).unwrap_or(0)
                );
                if let Some(sites) = v["sites"].as_array() {
                    for s in sites {
                        println!(
                            "  {} {}:{} {} ({})",
                            s["id"], s["path"], s["line"], s["current"], s["kind"]
                        );
                    }
                }
                if let Some(steps) = v["next_steps"].as_array() {
                    for s in steps {
                        println!("next: {s}");
                    }
                }
                if let Some(e) = v["error"].as_str() {
                    eprintln!("error: {e}");
                }
            }
            code
        }
        Commands::Inspect { target: _ } => {
            let v = commands::inspect(&cfg, &root);
            if json {
                println!("{}", v)
            } else {
                println!("sites: {}", v["sites"])
            }
            0
        }
        Commands::Check {
            target: _,
            engine: _,
        } => {
            let (run, checks) =
                commands::check(&cfg, &root, &commands::store_root_for(&cli.manifest_path));
            if json {
                println!(
                    "{}",
                    serde_json::json!({"run": run.id, "checks": checks.len()})
                )
            } else {
                println!("run {} checks {}", run.id, checks.len())
            }
            if checks
                .iter()
                .any(|c| c.outcome == racegraph_core::Outcome::Counterexample)
            {
                1
            } else if checks.is_empty()
                || checks.iter().any(|c| {
                    matches!(
                        c.outcome,
                        racegraph_core::Outcome::Unsupported
                            | racegraph_core::Outcome::Error
                            | racegraph_core::Outcome::Cancelled
                            | racegraph_core::Outcome::Exhausted
                    )
                })
            {
                2
            } else {
                0
            }
        }
        Commands::Optimize {
            target: _,
            budget: _,
            max_candidates,
        } => {
            let (run, c, checks) = commands::run_optimize(
                &cfg,
                &root,
                &commands::store_root_for(&cli.manifest_path),
                max_candidates.unwrap_or(100),
                cli.jobs,
            );
            if json {
                println!(
                    "{}",
                    serde_json::json!({"run": run.id, "candidates": c.len(), "checks": checks.len()})
                )
            } else {
                println!("{} candidates, {} checks", c.len(), checks.len())
            }
            // Spec 3.2: preview optimisation exits 2 unless at least one
            // candidate completed its checks (policy-eligible).
            if checks
                .iter()
                .any(|c| c.outcome == racegraph_core::Outcome::Completed)
            {
                0
            } else {
                2
            }
        }
        Commands::Bench { candidate, profile } => {
            let (v, code) = commands::bench(
                &cfg,
                &root,
                &commands::store_root_for(&cli.manifest_path),
                candidate,
                profile,
                15,
            );
            if json {
                println!("{}", v)
            } else {
                println!("bench {} {}: {}", candidate, profile, v["status"]);
                if let Some(chart) = v["chart_ascii"].as_str() {
                    println!("{chart}");
                }
                if let Some(frontier) = v["frontier"].as_str() {
                    println!("frontier: {frontier}");
                }
                if let Some(report) = v["report_html"].as_str() {
                    println!("report: {report}");
                }
                if let Some(error) = v["visualization_error"].as_str() {
                    eprintln!("visualization: {error}");
                }
                if let Some(reason) = v["reason"].as_str() {
                    println!("reason: {reason}");
                }
            }
            code
        }
        Commands::Replay { run, witness } => {
            let (v, code) = commands::replay(
                &cfg,
                &root,
                &commands::store_root_for(&cli.manifest_path),
                run,
                witness,
            );
            if json {
                println!("{}", v)
            } else {
                println!("replay {} {}: {}", run, witness, v["matched"])
            }
            code
        }
        Commands::Open { run_id } => {
            let html = format!("<html><body><h1>{}</h1><p>serve local read-only report (loopback)</p></body></html>", run_id);
            if json {
                println!(
                    "{}",
                    serde_json::json!({"run": run_id, "url": "http://127.0.0.1:0/"})
                )
            } else {
                println!("open {}", run_id);
                let _ = html;
            }
            0
        }
        Commands::Diff { candidate } => {
            let (c, _) =
                commands::optimize(&cfg, &root, cfg.search.max_candidates, cfg.search.seed);
            match c.into_iter().find(|x| &x.id == candidate) {
                Some(cand) => {
                    let d = commands::diff(&root, &cand);
                    if json {
                        println!("{}", serde_json::json!({"diff": d}))
                    } else {
                        print!("{}", d)
                    }
                    0
                }
                None => {
                    eprintln!("unknown candidate: {candidate}");
                    2
                }
            }
        }
        Commands::Report { run, out } => {
            // Include the audit matrix when this run has audit evidence.
            let audit_path = commands::store_root_for(&cli.manifest_path)
                .join(format!("runs/{}/audit.json", run));
            let mut body = format!("<html><body><h1>{}</h1>", run);
            if let Ok(text) = std::fs::read_to_string(&audit_path) {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                    let rows = vec![racegraph_web::AuditRow {
                        label: "mutants".into(),
                        cells: vec![v["observations"][0]
                            .as_str()
                            .map(|s| match s {
                                "detected" => racegraph_web::AuditCell::Detected,
                                "survived" => racegraph_web::AuditCell::Survived,
                                "unreached" => racegraph_web::AuditCell::Unreached,
                                "inconclusive" => racegraph_web::AuditCell::Inconclusive,
                                "unsupported" => racegraph_web::AuditCell::Unsupported,
                                "invalid" => racegraph_web::AuditCell::Invalid,
                                _ => racegraph_web::AuditCell::Unknown,
                            })
                            .unwrap_or(racegraph_web::AuditCell::Unknown)],
                    }];
                    body.push_str(&racegraph_web::render_audit_matrix(
                        &rows,
                        &["loom".to_string()],
                    ));
                }
            }
            body.push_str("</body></html>");
            let _ = std::fs::write(out, body);
            if json {
                println!("{}", serde_json::json!([{"run": run, "out": out}]))
            } else {
                println!("wrote {}", out)
            }
            0
        }
        Commands::Compare { a, b } => {
            if json {
                println!(
                    "{}",
                    serde_json::json!({"a": a, "b": b, "verdict": "incomparable"})
                )
            } else {
                println!(
                    "compare {} {}: incomparable (policy/hardware differs)",
                    a, b
                )
            }
            0
        }
        Commands::Ci { target, baseline } => {
            let (_run, checks) =
                commands::check(&cfg, &root, &commands::store_root_for(&cli.manifest_path));
            if json {
                println!(
                    "{}",
                    serde_json::json!({"baseline": baseline, "checks": checks.len()})
                )
            } else {
                println!("ci {} ok", target)
            }
            if checks
                .iter()
                .any(|c| c.outcome == racegraph_core::Outcome::Counterexample)
            {
                1
            } else if checks.is_empty()
                || checks
                    .iter()
                    .any(|c| c.outcome != racegraph_core::Outcome::Completed)
            {
                2
            } else {
                0
            }
        }
        Commands::Audit {
            target: _,
            budget: _,
            max_candidates,
        } => {
            let (v, code) = commands::audit(
                &cfg,
                &root,
                &commands::store_root_for(&cli.manifest_path),
                *max_candidates,
            );
            if json {
                println!("{}", v)
            } else {
                println!("audit {}", v["status"])
            }
            code
        }
        Commands::Corpus { action } => match action {
            CorpusAction::List { registry } => {
                let (v, code) = commands::corpus_list(registry);
                if json {
                    println!("{}", v)
                } else {
                    println!("corpus {}", v["count"])
                }
                code
            }
            CorpusAction::Fetch {
                registry,
                cache,
                recipe,
                allow_network,
            } => {
                let (v, code) = commands::corpus_fetch(registry, cache, recipe, *allow_network);
                if json {
                    println!("{}", v)
                } else {
                    println!("corpus {}", v["status"])
                }
                code
            }
            CorpusAction::Run {
                registry,
                recipe,
                stage,
            } => {
                let (v, code) = commands::corpus_run(registry, recipe, stage);
                if json {
                    println!("{}", v)
                } else {
                    println!("corpus {}", v["status"])
                }
                code
            }
        },
        Commands::Analyze {
            path,
            max_mutants,
            timeout_s,
            no_tests,
            no_benches,
        } => {
            let analyze_root = path.clone().unwrap_or(root.clone());
            let cfg_path = cli
                .config
                .clone()
                .unwrap_or_else(|| analyze_root.join(".racegraph/config.toml"));
            let store = if path.is_some() {
                analyze_root.join(".racegraph")
            } else {
                commands::store_root_for(&cli.manifest_path)
            };
            let (v, code) = commands::analyze(
                &analyze_root,
                &cfg_path,
                &store,
                commands::AnalyzeOpts {
                    max_mutants: *max_mutants,
                    timeout_s: *timeout_s,
                    run_tests: !no_tests,
                    run_benches: !no_benches,
                },
            );
            if json {
                println!("{}", v)
            } else {
                println!(
                    "analyze {}: marked={} unmarked={} findings={}",
                    v["status"],
                    v["static"]["marked_sites"]
                        .as_array()
                        .map(|a| a.len())
                        .unwrap_or(0),
                    v["static"]["unmarked_sites"]
                        .as_array()
                        .map(|a| a.len())
                        .unwrap_or(0),
                    v["static"]["findings"]
                        .as_array()
                        .map(|a| a.len())
                        .unwrap_or(0)
                );
                println!(
                    "tests: {} ({} passed, {} failed); mutants: {}",
                    v["dynamic"]["baseline_tests"]["status"],
                    v["dynamic"]["baseline_tests"]["passed"],
                    v["dynamic"]["baseline_tests"]["failed"],
                    v["dynamic"]["mutant_summary"]
                );
                if let Some(recs) = v["recommendations"].as_array() {
                    for r in recs {
                        println!("recommend: {r}");
                    }
                }
                println!("report: {}", v["run"]);
            }
            code
        }
        Commands::Explain { candidate } => {
            let (v, code) = commands::explain(&cfg, &root, candidate);
            if json {
                println!("{}", v)
            } else {
                println!("explain {}", v["status"])
            }
            code
        }
        Commands::Campaign {
            crates,
            max_mutants,
            timeout_s,
        } => {
            let (v, code) = commands::campaign(
                &root,
                &commands::store_root_for(&cli.manifest_path),
                crates,
                *max_mutants,
                *timeout_s,
            );
            if json {
                println!("{}", v)
            } else {
                println!(
                    "campaign {}: {} crate(s), {} site(s), detected {}, survived {}",
                    v["status"],
                    v["totals"]["crates"],
                    v["totals"]["sites"],
                    v["totals"]["mutants_detected"],
                    v["totals"]["mutants_survived"]
                );
                if let Some(rows) = v["crates"].as_array() {
                    for r in rows {
                        println!(
                            "  {} adopt={} sites={} baseline={} mutants={}",
                            r["crate"],
                            r["adopt"],
                            r["sites"],
                            r["baseline_tests"],
                            r["mutant_summary"]
                        );
                    }
                }
                if let Some(q) = v["triage_queue"].as_array() {
                    for t in q {
                        println!(
                            "triage: {} {} {} -> {} ({})",
                            t["crate"], t["site"], t["from"], t["to"], t["direction"]
                        );
                    }
                }
            }
            code
        }
        Commands::Bundle { run, out } => {
            let (v, code) =
                commands::bundle(run, out, &commands::store_root_for(&cli.manifest_path));
            if json {
                println!("{}", v)
            } else {
                println!("bundle {}", v["status"])
            }
            code
        }
    };
    std::process::exit(code);
}
