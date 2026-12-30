use elmee_web_tools::build_fetch_engine;
use elmee_web_tools_core::build_fetch_client;
use elmee_web_tools_core::fetch::format_doc;
use elmee_web_tools_core::types::{FetchFormat, FetchOptions};
use std::process::ExitCode;
use std::time::Duration;

const VERSION: &str = env!("CARGO_PKG_VERSION");

const HELP: &str = "\
web_fetch — fast Markdown-first HTTP/HTML/PDF/local fetcher (15-min cache)

USAGE:
  web_fetch [OPTIONS] <URL|FILE|->...   (up to 8 targets fetched in parallel)

OPTIONS:
  -f, --find <TEXT>      Search page(s) with line numbers (supports a|b OR, windows long lines)
  -q, --query <TOPIC>    Extract top query-relevant passages (BM25 highlights)
  -s, --section <NAME>   Read one Markdown section by heading name
  -o, --outline          Show only headings with line numbers
  -L, --lines <A-B>      Read exact 1-based line range (e.g. 1-120)
  -m, --max-chars <N>    Character budget (default: 12000; split across batch URLs)
  --format <FMT>         markdown | text | raw (default: markdown)
  --base-url <URL>       Base URL for resolving relative links in local HTML files / stdin (`-`)
  --user-agent <UA>      Override HTTP User-Agent header
  --timeout <SECS>       Timeout per URL (default: 15 single / 8 batch)
  --allow-private        Allow fetching localhost / private IP ranges (blocked by default)
  --raw                  Emit raw body without <fetched-web-content> fence (format=raw, max-chars=200000)
  --exact-url | --no-cache | --json
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("web_fetch {VERSION}");
        return ExitCode::SUCCESS;
    }

    let (urls, mut opts, timeout_explicit) = match parse_args(&args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!(
                "error: {e}\nValid syntax: web_fetch <URL|FILE|->... [--find TEXT] [--query TOPIC] [--section HEADING] [--outline] [--lines A-B] [-m CHARS]"
            );
            return ExitCode::from(2);
        }
    };

    if urls.len() > 1 {
        opts.batch_mode = true;
        opts.max_chars = (opts.max_chars / urls.len().min(8)).max(2_000);
        if !timeout_explicit {
            opts.timeout = Duration::from_secs(8);
        }
    }

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: failed to start runtime: {e}");
            return ExitCode::FAILURE;
        }
    };

    let engine = build_fetch_engine();
    rt.block_on(async move {
        let client = match build_fetch_client(
            opts.timeout,
            opts.allow_private,
            opts.user_agent.as_deref(),
        ) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        };
        if urls.len() == 1 {
            match engine.fetch_url(&client, &urls[0], &opts).await {
                Ok(doc) => {
                    if opts.json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        print!("{}", format_doc(&doc, &opts));
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    ExitCode::FAILURE
                }
            }
        } else {
            if urls.len() > 8 {
                eprintln!(
                    "warning: batch mode accepts at most 8 URLs; ignoring {} extra target(s)",
                    urls.len() - 8
                );
            }
            let results = engine.fetch_many(&client, &urls, &opts).await;
            let any_ok = results.iter().any(|(_, r)| r.is_ok());
            if opts.json {
                let items: Vec<serde_json::Value> = results
                    .into_iter()
                    .map(|(u, r)| match r {
                        Ok(d) => serde_json::to_value(d).unwrap_or(serde_json::Value::Null),
                        Err(e) => serde_json::json!({ "url": u, "error": e }),
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&items).unwrap_or_else(|_| "[]".into())
                );
            } else {
                for (idx, (u, res)) in results.into_iter().enumerate() {
                    if idx > 0 {
                        println!();
                    }
                    match res {
                        Ok(doc) => print!("{}", format_doc(&doc, &opts)),
                        Err(e) => eprintln!("Failed {u}: {e}"),
                    }
                }
            }
            if any_ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
    })
}

fn parse_args(args: &[String]) -> Result<(Vec<String>, FetchOptions, bool), String> {
    let (mut opts, mut fmt_exp, mut max_exp, mut to_exp, mut urls, mut i) =
        (FetchOptions::default(), false, false, false, Vec::new(), 0);
    if std::env::var("WEB_FETCH_ALLOW_PRIVATE")
        .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
        .unwrap_or(false)
    {
        opts.allow_private = true;
    }
    let next = |i: &mut usize, flag: &str| -> Result<&str, String> {
        *i += 1;
        args.get(*i)
            .map(String::as_str)
            .ok_or_else(|| format!("missing value for {flag}"))
    };
    while i < args.len() {
        match args[i].as_str() {
            "-s" | "--section" | "--heading" => {
                opts.section = Some(next(&mut i, "--section")?.into())
            }
            "-o" | "--outline" | "--toc" => opts.outline_only = true,
            "-f" | "--find" | "--grep" => opts.find = Some(next(&mut i, "--find")?.into()),
            "-q" | "--query" | "--highlights" => opts.query = Some(next(&mut i, "--query")?.into()),
            "-L" | "--lines" => opts.lines = Some(parse_line_range(next(&mut i, "--lines")?)?),
            "-m" | "--max-chars" => {
                let v = next(&mut i, "--max-chars")?;
                opts.max_chars = v
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --max-chars: {v}"))?
                    .clamp(500, 200_000);
                max_exp = true;
            }
            "--format" => {
                let v = next(&mut i, "--format")?;
                opts.format = match v.to_ascii_lowercase().as_str() {
                    "markdown" | "md" => FetchFormat::Markdown,
                    "text" | "txt" => FetchFormat::Text,
                    "raw" | "html" => FetchFormat::Raw,
                    other => {
                        return Err(format!(
                            "unknown format '{other}' (expected: markdown, text, raw)"
                        ));
                    }
                };
                fmt_exp = true;
            }
            "--base-url" => opts.base_url = Some(next(&mut i, "--base-url")?.into()),
            "--user-agent" => opts.user_agent = Some(next(&mut i, "--user-agent")?.into()),
            "--timeout" => {
                let v = next(&mut i, "--timeout")?;
                opts.timeout = Duration::from_secs(
                    v.parse::<u64>()
                        .map_err(|_| format!("invalid --timeout: {v}"))?
                        .clamp(1, 120),
                );
                to_exp = true;
            }
            "--allow-private" => opts.allow_private = true,
            "--exact-url" => opts.exact_url = true,
            "--no-cache" => opts.no_cache = true,
            "--raw" => {
                opts.raw_frame = true;
                if !fmt_exp {
                    opts.format = FetchFormat::Raw;
                }
                if !max_exp {
                    opts.max_chars = 200_000;
                }
            }
            "--json" => opts.json = true,
            "--" => {
                urls.extend(args[i + 1..].iter().cloned());
                break;
            }
            "-" => urls.push("-".into()),
            other if other.starts_with('-') => return Err(format!("unknown flag: {other}")),
            u => urls.push(u.into()),
        }
        i += 1;
    }
    if urls.is_empty() {
        return Err("at least one URL, file path, or `-` (stdin) is required".into());
    }
    let modes = usize::from(opts.outline_only)
        + usize::from(opts.section.is_some())
        + usize::from(opts.find.is_some())
        + usize::from(opts.query.is_some())
        + usize::from(opts.lines.is_some());
    if modes > 1 {
        return Err("choose only one view mode at a time (--outline, --section, --find, --query, or --lines)".into());
    }
    Ok((urls, opts, to_exp))
}

fn parse_line_range(s: &str) -> Result<(usize, usize), String> {
    if let Some((a, b)) = s.split_once('-').or_else(|| s.split_once(':')) {
        let start: usize = a
            .trim()
            .parse()
            .map_err(|_| format!("invalid line range: {s}"))?;
        let end: usize = b
            .trim()
            .parse()
            .map_err(|_| format!("invalid line range: {s}"))?;
        if start == 0 || end < start {
            return Err(format!("invalid line range: {s} (use 1-based START-END)"));
        }
        Ok((start, end))
    } else {
        let start: usize = s
            .trim()
            .parse()
            .map_err(|_| format!("invalid line range: {s}"))?;
        if start == 0 {
            return Err("line numbers are 1-based".into());
        }
        Ok((start, start + 149))
    }
}
