use std::path::PathBuf;
use std::sync::Arc;

use anchor_core::{DownloadRequest, Engine, EngineConfig, Progress, ProgressFn, RefreshRequest};

#[tokio::main]
async fn main() {
    #[cfg(feature = "failpoints")]
    let _fail = fail::FailScenario::setup();

    if let Err(err) = run().await {
        eprintln!("anchor-cli: {err}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let command = args.next().ok_or_else(usage)?;
    match command.as_str() {
        "download" => run_download(args).await,
        "list" => run_list(args).await,
        "pause" => run_pause(args).await,
        "resume" => run_resume(args).await,
        "refresh" => run_refresh(args).await,
        "remove" => run_remove(args).await,
        _ => Err(usage()),
    }
}

async fn run_download(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let url = args.next().ok_or_else(usage)?;
    let mut out = None::<PathBuf>;
    let mut data_dir = None::<PathBuf>;
    let mut json_events = false;
    let mut headers = Vec::new();
    let mut conns = None::<usize>;
    let mut checksum = None::<String>;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => {
                out = Some(PathBuf::from(args.next().ok_or_else(usage)?));
            }
            "--data-dir" => {
                data_dir = Some(PathBuf::from(args.next().ok_or_else(usage)?));
            }
            "--conns" => {
                let n: usize = args
                    .next()
                    .ok_or_else(usage)?
                    .parse()
                    .map_err(|e| format!("invalid --conns: {e}"))?;
                conns = Some(n);
            }
            "--checksum" => {
                checksum = Some(parse_sha256_flag(&args.next().ok_or_else(usage)?)?);
            }
            "--json-events" => json_events = true,
            "--header" => {
                let value = args.next().ok_or_else(usage)?;
                let (name, value) = value
                    .split_once(':')
                    .ok_or_else(|| "--header expects 'Name: value'".to_string())?;
                headers.push((name.trim().to_string(), value.trim().to_string()));
            }
            _ => return Err(format!("unknown argument {arg:?}\n{}", usage())),
        }
    }

    let out = out.ok_or_else(usage)?;
    let mut config = EngineConfig::default();
    if let Some(c) = conns {
        config.max_conns = c;
    }
    let mut request = DownloadRequest::new(url, out);
    request.headers = headers;
    if let Some(hex) = checksum {
        request = request.with_checksum(SHA256_ALGO, hex);
    }
    if json_events {
        request = request.on_progress_shared(progress_callback());
    }

    let done = if let Some(dir) = data_dir {
        let engine = Engine::open(config, dir.clone())
            .await
            .map_err(|e| e.to_string())?;
        let job = engine.enqueue(request).await.map_err(|e| e.to_string())?;
        match job.join().await {
            Ok(completed) => completed,
            Err(e) => {
                let snap = job.snapshot().await.ok();
                if let Some(s) = snap {
                    if matches!(
                        s.state,
                        anchor_core::JobState::Failed(anchor_core::FailKind::SourceChanged)
                    ) {
                        eprintln!(
                            "anchor-cli: download needs address refresh: anchor-cli refresh {} <new-url> --data-dir {}",
                            s.id,
                            dir.display()
                        );
                        std::process::exit(2);
                    }
                }
                return Err(e.to_string());
            }
        }
    } else {
        Engine::new(config)
            .download(request)
            .await
            .map_err(|e| e.to_string())?
    };
    if json_events {
        let event = serde_json::json!({
            "type": "completed",
            "path": done.path,
            "file_name": done.file_name,
            "size": done.size,
        });
        println!("{event}");
    } else {
        println!("Downloaded {} bytes to {}", done.size, done.path.display());
    }
    Ok(())
}

async fn run_list(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let mut data_dir = None::<PathBuf>;
    let mut json = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--data-dir" => {
                data_dir = Some(PathBuf::from(args.next().ok_or_else(usage)?));
            }
            "--json" => json = true,
            _ => return Err(format!("unknown argument {arg:?}\n{}", usage())),
        }
    }

    let data_dir = data_dir.ok_or_else(usage)?;
    let engine = Engine::open(EngineConfig::default(), data_dir)
        .await
        .map_err(|e| e.to_string())?;

    let snapshots = engine.snapshot().await.map_err(|e| e.to_string())?;
    if json {
        let values: Vec<serde_json::Value> = snapshots
            .iter()
            .map(|s| {
                serde_json::json!({
                    "id": s.id,
                    "url": s.url,
                    "file_name": s.file_name,
                    "state": format!("{:?}", s.state),
                    "downloaded": s.downloaded,
                    "total": s.total,
                    "detail": s.detail,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string(&values).map_err(|e| e.to_string())?
        );
    } else {
        println!("{:<20} {:<15} {:<15} URL", "JOB ID", "STATE", "PROGRESS");
        for s in &snapshots {
            let total = s.total.map(|t| t.to_string()).unwrap_or_else(|| "?".into());
            let prog = format!("{}/{}", s.downloaded, total);
            println!(
                "{:<20} {:<15} {:<15} {}",
                s.id,
                format!("{:?}", s.state),
                prog,
                s.url
            );
        }
    }
    Ok(())
}

async fn run_pause(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let job_id = args.next().ok_or_else(usage)?;
    if job_id.starts_with("--") {
        return Err(usage());
    }
    let mut data_dir = None::<PathBuf>;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--data-dir" => {
                data_dir = Some(PathBuf::from(args.next().ok_or_else(usage)?));
            }
            _ => return Err(format!("unknown argument {arg:?}\n{}", usage())),
        }
    }

    let data_dir = data_dir.ok_or_else(usage)?;
    let engine = Engine::open(EngineConfig::default(), data_dir)
        .await
        .map_err(|e| e.to_string())?;

    let job = engine.job(&job_id).await.map_err(|e| e.to_string())?;
    job.pause().await.map_err(|e| e.to_string())?;
    println!("Paused job {job_id}");
    Ok(())
}

async fn run_resume(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let mut job_id = None::<String>;
    let mut data_dir = None::<PathBuf>;
    let mut json_events = false;
    let mut conns = None::<usize>;

    while let Some(arg) = args.next() {
        if !arg.starts_with("--") && job_id.is_none() && data_dir.is_none() {
            job_id = Some(arg);
        } else {
            match arg.as_str() {
                "--data-dir" => {
                    data_dir = Some(PathBuf::from(args.next().ok_or_else(usage)?));
                }
                "--conns" => {
                    let n: usize = args
                        .next()
                        .ok_or_else(usage)?
                        .parse()
                        .map_err(|e| format!("invalid --conns: {e}"))?;
                    conns = Some(n);
                }
                "--json-events" => json_events = true,
                _ => return Err(format!("unknown argument {arg:?}\n{}", usage())),
            }
        }
    }
    let data_dir = data_dir.ok_or_else(usage)?;
    let mut config = EngineConfig::default();
    if let Some(c) = conns {
        config.max_conns = c;
    }
    let engine = Engine::open(config, data_dir.clone())
        .await
        .map_err(|e| e.to_string())?;

    if let Some(id) = job_id {
        let job = engine.job(&id).await.map_err(|e| e.to_string())?;
        let snap = job.snapshot().await.map_err(|e| e.to_string())?;
        if matches!(
            snap.state,
            anchor_core::JobState::Failed(anchor_core::FailKind::SourceChanged)
        ) {
            eprintln!(
                "anchor-cli: download needs address refresh: anchor-cli refresh {} <new-url> --data-dir {}",
                snap.id,
                data_dir.display()
            );
            std::process::exit(2);
        }
        if json_events {
            let event = serde_json::json!({
                "type": "resumed",
                "id": snap.id,
                "state": format!("{:?}", snap.state),
                "downloaded": snap.downloaded,
                "total": snap.total,
            });
            println!("{event}");
        }
        job.resume().await.map_err(|e| e.to_string())?;
        match job.join().await {
            Ok(_) => {}
            Err(e) => {
                let snap = job.snapshot().await.ok();
                if let Some(s) = snap {
                    if matches!(
                        s.state,
                        anchor_core::JobState::Failed(anchor_core::FailKind::SourceChanged)
                    ) {
                        eprintln!(
                            "anchor-cli: download needs address refresh: anchor-cli refresh {} <new-url> --data-dir {}",
                            s.id,
                            data_dir.display()
                        );
                        std::process::exit(2);
                    }
                }
                return Err(e.to_string());
            }
        }
        if json_events {
            let event = serde_json::json!({ "type": "resume-done", "resumed": 1 });
            println!("{event}");
        } else {
            println!("Resumed job {id}");
        }
    } else {
        let mut resumed = 0usize;
        for snap in engine.snapshot().await.map_err(|e| e.to_string())? {
            let job = engine.job(&snap.id).await.map_err(|e| e.to_string())?;
            if json_events {
                let event = serde_json::json!({
                    "type": "resumed",
                    "id": snap.id,
                    "state": format!("{:?}", snap.state),
                    "downloaded": snap.downloaded,
                    "total": snap.total,
                });
                println!("{event}");
            }
            job.resume().await.map_err(|e| e.to_string())?;
            job.join().await.map_err(|e| e.to_string())?;
            resumed += 1;
        }

        if json_events {
            let event = serde_json::json!({ "type": "resume-done", "resumed": resumed });
            println!("{event}");
        } else {
            println!("Resumed {resumed} job(s)");
        }
    }
    Ok(())
}

async fn run_refresh(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let job_id = args.next().ok_or_else(usage)?;
    if job_id.starts_with("--") {
        return Err(usage());
    }
    let new_url = args.next().ok_or_else(usage)?;
    if new_url.starts_with("--") {
        return Err(usage());
    }

    let mut data_dir = None::<PathBuf>;
    let mut headers = Vec::new();
    let mut force = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--data-dir" => {
                data_dir = Some(PathBuf::from(args.next().ok_or_else(usage)?));
            }
            "--header" => {
                let value = args.next().ok_or_else(usage)?;
                let (name, value) = value
                    .split_once(':')
                    .ok_or_else(|| "--header expects 'Name: value'".to_string())?;
                headers.push((name.trim().to_string(), value.trim().to_string()));
            }
            "--force" => force = true,
            _ => return Err(format!("unknown argument {arg:?}\n{}", usage())),
        }
    }

    let data_dir = data_dir.ok_or_else(usage)?;
    let engine = Engine::open(EngineConfig::default(), data_dir)
        .await
        .map_err(|e| e.to_string())?;

    let job = engine.job(&job_id).await.map_err(|e| e.to_string())?;
    let mut req = RefreshRequest::new(new_url).force(force);
    for (name, val) in headers {
        req = req.with_header(name, val);
    }
    job.refresh(req).await.map_err(|e| e.to_string())?;
    println!("Refreshed job {job_id}");
    Ok(())
}

async fn run_remove(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let job_id = args.next().ok_or_else(usage)?;
    if job_id.starts_with("--") {
        return Err(usage());
    }
    let mut data_dir = None::<PathBuf>;
    let mut delete_file = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--data-dir" => {
                data_dir = Some(PathBuf::from(args.next().ok_or_else(usage)?));
            }
            "--delete-file" => delete_file = true,
            _ => return Err(usage()),
        }
    }

    let data_dir = data_dir.ok_or_else(usage)?;
    let engine = Engine::open(EngineConfig::default(), &data_dir)
        .await
        .map_err(|e| e.to_string())?;

    engine
        .remove(&job_id, delete_file)
        .await
        .map_err(|e| e.to_string())?;
    println!("Removed job {job_id}");
    Ok(())
}

/// The only checksum algorithm the engine verifies (`anchor_core` job verification).
const SHA256_ALGO: &str = "sha256";

/// `--checksum` takes the bare sha256 digest: 64 hex digits, case-insensitive.
fn parse_sha256_flag(value: &str) -> Result<String, String> {
    let hex = value.trim();
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "--checksum expects a 64-hex-digit sha256 digest, got {value:?}"
        ));
    }
    Ok(hex.to_ascii_lowercase())
}

/// JSON progress events at the plan's ~10 Hz throttle, shared by `download` and `resume`.
fn progress_callback() -> ProgressFn {
    Arc::new(|p: Progress| {
        let event = serde_json::json!({
            "type": "progress",
            "downloaded": p.downloaded,
            "total": p.total,
        });
        println!("{event}");
    })
}

fn usage() -> String {
    "usage:\n  anchor-cli download <url> --out <dir> [--data-dir <dir>] [--conns <num>] [--checksum <sha256-hex>] [--json-events] [--header 'Name: value']\n  anchor-cli list --data-dir <dir> [--json]\n  anchor-cli pause <job-id> --data-dir <dir>\n  anchor-cli resume [<job-id>] --data-dir <dir> [--conns <num>] [--json-events]\n  anchor-cli refresh <job-id> <new-url> --data-dir <dir> [--header 'Name: value'] [--force]\n  anchor-cli remove <job-id> --data-dir <dir> [--delete-file]"
        .to_string()
}
