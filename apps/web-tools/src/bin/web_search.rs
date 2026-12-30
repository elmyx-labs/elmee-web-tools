use elmee_web_tools::build_search_router;
use elmee_web_tools_core::build_http_client;
use elmee_web_tools_core::search::{format_batch_search, format_search};
use elmee_web_tools_core::types::{SearchCategory, SearchOptions, TimeRange};
use std::process::ExitCode;
use std::time::Duration;

const VERSION: &str = env!("CARGO_PKG_VERSION");

const HELP: &str = "\
web_search — fast, token-economical web search CLI for agents

USAGE:
  web_search [OPTIONS] <QUERY>...
  web_search [OPTIONS] -q <Q1> -q <Q2> ...   (2-4 parallel queries, cross-deduplicated)

OPTIONS:
  -q, --query <TEXT>     Add query to batch (up to 8; 2-4 recommended)
  -n, --limit <N>        Max results per query (default: 8 single / 6 batch)
  -H, --highlights       Fetch top 3 pages and extract BM25 passages inline (--read N for 1..6)
  -l, --lang <CODE>      Result language hint (en, ru, de, fr, uk, ja, all; default: provider default)
  -c, --category <CAT>   general | code | science | news (code/science/news work with 0 API keys)
  -t, --time <RANGE>     day | week | month | year
  -p, --page <N>         Results page 1..5 (default: 1)
  -d, --domain <HOST>    Include domain; -x/--exclude <HOST> to exclude
  -b, --backend <NAME>   auto | searxng | public | serper | brave | kagi | exa | tavily | google
  --no-cache | --json    Bypass 15-min cache | output JSON
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("web_search {VERSION}");
        return ExitCode::SUCCESS;
    }

    let router = build_search_router();
    let (queries, mut opts, limit_explicit) = match parse_args(&args).and_then(|(qs, mut o, le)| {
        o.backend = router.validate_backend(&o.backend)?;
        Ok((qs, o, le))
    }) {
        Ok(v) => v,
        Err(e) => {
            eprintln!(
                "error: {e}\nValid syntax: web_search [-q \"q1\" -q \"q2\"] [-n N] [-H] [-l lang] [-c general|code|science|news] [-t day|week|month|year] [-p 1..5] <query>"
            );
            return ExitCode::from(2);
        }
    };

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

    rt.block_on(async move {
        let client = match build_http_client(Duration::from_secs(10)) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        };
        if queries.len() == 1 {
            opts.query = queries[0].clone();
            match router.run_search(&client, &opts).await {
                Ok(resp) => {
                    if opts.json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&resp).unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        print!("{}", format_search(&resp));
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    ExitCode::FAILURE
                }
            }
        } else {
            if queries.len() > 8 {
                eprintln!(
                    "warning: batch mode accepts at most 8 queries; ignoring {} extra query(s)",
                    queries.len() - 8
                );
            }
            if !limit_explicit {
                opts.limit = if queries.len() >= 4 { 5 } else { 6 };
            }
            match router.run_search_batch(&client, &queries, &opts).await {
                Ok(batch) => {
                    if opts.json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&batch).unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        print!("{}", format_batch_search(&batch));
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    ExitCode::FAILURE
                }
            }
        }
    })
}

fn parse_args(args: &[String]) -> Result<(Vec<String>, SearchOptions, bool), String> {
    let (mut opts, mut limit_explicit, mut batch, mut words, mut i) =
        (SearchOptions::default(), false, Vec::new(), Vec::new(), 0);
    let next = |i: &mut usize, flag: &str| -> Result<&str, String> {
        *i += 1;
        args.get(*i)
            .map(String::as_str)
            .ok_or_else(|| format!("missing value for {flag}"))
    };
    while i < args.len() {
        match args[i].as_str() {
            "-q" | "--query" => {
                let t = next(&mut i, "--query")?.trim();
                if !t.is_empty() {
                    batch.push(t.to_string());
                }
            }
            "-n" | "--limit" | "--num" | "--count" | "--max-results" | "--top" => {
                let v = next(&mut i, "--limit")?;
                opts.limit = v
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --limit: {v}"))?
                    .clamp(1, 20);
                limit_explicit = true;
            }
            "-p" | "--page" => {
                let v = next(&mut i, "--page")?;
                opts.page = v
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --page: {v}"))?
                    .clamp(1, 5);
            }
            "-c" | "--category" | "--topic" => {
                opts.category = SearchCategory::parse(next(&mut i, "--category")?)?
            }
            "-t" | "--time" | "--recency" | "--time-range" => {
                opts.time_range = Some(TimeRange::parse(next(&mut i, "--time")?)?)
            }
            "-d" | "--domain" | "--include-domain" | "--include-domains" => {
                opts.include_domains.extend(
                    next(&mut i, "--domain")?
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                );
            }
            "-x" | "--exclude" | "--exclude-domain" | "--exclude-domains" => {
                opts.exclude_domains.extend(
                    next(&mut i, "--exclude")?
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                );
            }
            "-H" | "--highlights" => {
                if opts.highlights_count == 0 {
                    opts.highlights_count = 3;
                }
            }
            "--read" => {
                let v = next(&mut i, "--read")?;
                opts.highlights_count = v
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --read: {v}"))?
                    .clamp(1, 6);
            }
            "-l" | "--lang" | "--language" => opts.lang = Some(next(&mut i, "--lang")?.into()),
            "-b" | "--backend" => opts.backend = next(&mut i, "--backend")?.into(),
            "--no-cache" => opts.no_cache = true,
            "--json" => opts.json = true,
            "--" => {
                words.extend(args[i + 1..].iter().cloned());
                break;
            }
            other if other.starts_with('-') => return Err(format!("unknown flag: {other}")),
            word => words.push(word.into()),
        }
        i += 1;
    }
    let pos = words.join(" ").trim().to_string();
    if !pos.is_empty() {
        batch.push(pos);
    }
    if batch.is_empty() {
        return Err("search query is required".into());
    }
    Ok((batch, opts, limit_explicit))
}
