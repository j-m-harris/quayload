//! Command-line sync. Reports by default, and changes the phone only with `--apply`.

use anyhow::{Context, Result, bail};
use quayload_sync::execute::Event;
use quayload_sync::plan::{Options, Plan};
use quayload_sync::progress::{Tracker, about, took};
use quayload_sync::session::{Request, Source, apply, compare};
use std::io::{BufRead, IsTerminal, Write};
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

const USAGE: &str = "\
usage: mtp-sync <local-folder> <phone-folder> [options]

Reports what a sync would do. Nothing changes without --apply.

  --apply        carry out the sync, asking before overwriting or deleting anything
  --trust-size   accept phone files whose size matches but whose date doesn't
  --delete       delete files that exist only on the phone
  --skip a,b     leave out files with these extensions, on both sides, such as --skip nfo,sfv,sh
  --storage name use this storage of the phone, such as 'SD card'. The default is the phone's own
  --full         list every action, not only the first few of each kind";

#[tokio::main]
async fn main() -> Result<()> {
    let (mut carry_out, mut full, mut options) = (false, false, Options::default());
    let mut folders = Vec::new();
    let mut storage = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--apply" => carry_out = true,
            "--full" => full = true,
            "--trust-size" => options.trust_size = true,
            "--skip" => {
                let list = args.next().context("--skip needs a list of extensions")?;
                let extensions = list
                    .split(',')
                    .map(|e| e.trim().trim_start_matches('.').to_lowercase());
                options.skip.extend(extensions.filter(|e| !e.is_empty()));
            }
            "--storage" => storage = Some(args.next().context("--storage needs a name")?),
            "--delete" => options.delete = true,
            flag if flag.starts_with('-') => bail!("unknown option {flag}\n\n{USAGE}"),
            _ => folders.push(arg),
        }
    }
    let [local, phone_folder] = folders.as_slice() else {
        bail!("{USAGE}")
    };
    let started = Instant::now();
    let request = Request {
        source: Source::Usb,
        local: PathBuf::from(local),
        storage,
        phone_folder: phone_folder.clone(),
        options,
    };
    let live = std::io::stdout().is_terminal();
    let mut tracker = Tracker::compare(&request, started);
    let compared = compare(request, |event| {
        tracker.on(&event, Instant::now());
        if live {
            show(&mut tracker);
        }
        ControlFlow::Continue(())
    })
    .await;
    tracker.end(compared.is_ok(), Instant::now());
    if live {
        print!("\r\x1b[K");
    }
    let comparison = compared?;
    let plan = &comparison.plan;
    println!(
        "{} files here, {} on the phone ({}), compared in {}\n",
        comparison.local_files,
        comparison.phone_files,
        comparison.storage,
        took(started.elapsed())
    );
    report(plan, &comparison.hidden, comparison.free_space, full);

    let started = Instant::now();
    if let Some(time) = Tracker::sync(&comparison, started).snapshot(started).left
        && !plan.is_empty()
    {
        println!("Estimated time: {}.", about(time));
    }

    if !carry_out {
        println!("\nNothing was changed. Add --apply to carry this out.");
        return Ok(());
    }
    if !comparison.fits() {
        bail!("not enough free space on the phone");
    }
    if plan.is_irreversible() {
        confirm(plan)?;
    }

    let stop = Arc::new(AtomicBool::new(false));
    let on_signal = stop.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            on_signal.store(true, Ordering::Relaxed);
        }
    });
    let started = Instant::now();
    let mut tracker = Tracker::sync(&comparison, started);
    let outcome = apply(&comparison, |event| {
        tracker.on(&event, Instant::now());
        if live {
            print!("\r\x1b[K");
        }
        match event {
            Event::Moved { from, to } => println!("moved    {from} -> {to}"),
            Event::Deleted { path } => println!("deleted  {path}"),
            Event::RemovedEmptyFolder { path } => println!("removed  {path} (empty folder)"),
            Event::Sent { path, .. } => println!("sent     {path}"),
            _ => {}
        }
        if live {
            show(&mut tracker);
        }
        if stop.load(Ordering::Relaxed) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })
    .await;
    tracker.end(outcome.is_ok(), Instant::now());
    if live {
        print!("\r\x1b[K");
    }
    outcome?;
    println!("\nDone in {}.", took(started.elapsed()));
    Ok(())
}

/// One line that the next one replaces.
fn show(tracker: &mut Tracker) {
    let now = tracker.snapshot(Instant::now());
    let Some(stage) = now.current() else { return };
    let mut line = format!("{:.0}%  {}", now.fraction * 100., stage.stage.title());
    if let Some(total) = stage.total.filter(|total| *total > 1) {
        line += &format!(", {} of {total}", stage.done);
    }
    if let Some(speed) = now.speed {
        line += &format!(", {}/s", mb(speed as u64));
    }
    if let Some(left) = now.left {
        line += &format!(", {} left", about(left));
    }
    print!("\r{line}\x1b[K");
    let _ = std::io::stdout().flush();
}

fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1e6)
}

fn section(title: &str, lines: impl ExactSizeIterator<Item = String>, full: bool) {
    let count = lines.len();
    if count == 0 {
        return;
    }
    println!("{title}: {count}");
    let shown = if full { count } else { 5 };
    lines.take(shown).for_each(|line| println!("    {line}"));
    if count > shown {
        println!("    ... and {} more (--full lists them)", count - shown);
    }
}

fn report(plan: &Plan, hidden: &[String], free: u64, full: bool) {
    println!("Already matching or movable: {}", plan.matched.len());
    if plan.matched_by_size_only > 0 {
        println!(
            "    {} of these accepted on size alone",
            plan.matched_by_size_only
        );
    }
    if plan.would_match_by_size > 0 {
        println!(
            "    {} files to send match the phone's by size but not by date. --trust-size keeps the phone's copies",
            plan.would_match_by_size
        );
    }
    section(
        "Move on the phone",
        plan.moves.iter().map(|m| format!("{} -> {}", m.from, m.to)),
        full,
    );
    section(
        "Upload",
        plan.uploads
            .iter()
            .map(|f| format!("{} ({})", f.path, mb(f.size))),
        full,
    );
    section(
        "Remove leftover temporary files",
        plan.leftovers.iter().map(|e| e.path.clone()),
        full,
    );
    section(
        "Only on the phone, left alone",
        plan.only_on_phone.iter().map(|e| e.path.clone()),
        full,
    );
    section(
        "SKIPPED by --skip",
        plan.skipped.iter().map(|f| f.path.clone()),
        full,
    );
    section(
        "SKIPPED because hidden (name starts with a dot)",
        hidden.iter().cloned(),
        full,
    );
    section("Can't be synced", plan.problems.iter().cloned(), full);
    println!(
        "To send: {}. Space needed: {}. Free: {}.",
        mb(plan.upload_bytes()),
        mb(plan.space_needed()),
        mb(free)
    );
    if plan.space_needed() > free {
        println!("NOT ENOUGH FREE SPACE on the phone.");
    }
    if plan.replacements.is_empty() && plan.deletions.is_empty() {
        println!("\nNo files would be overwritten or deleted.");
        return;
    }
    println!("\nCAN'T BE UNDONE:");
    // Always in full: this is what the person is asked to approve.
    let replacements = plan.replacements.iter();
    section(
        "Overwrite on the phone",
        replacements.map(|r| {
            format!(
                "{} ({} -> {})",
                r.phone_path,
                mb(r.old_size),
                mb(r.file.size)
            )
        }),
        true,
    );
    section(
        "Delete from the phone",
        plan.deletions
            .iter()
            .map(|e| format!("{} ({})", e.path, mb(e.size))),
        true,
    );
}

fn confirm(plan: &Plan) -> Result<()> {
    print!(
        "\nOverwrite {} and delete {} files on the phone? Type yes to continue: ",
        plan.replacements.len(),
        plan.deletions.len()
    );
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    if answer.trim() != "yes" {
        bail!("cancelled: nothing was changed");
    }
    Ok(())
}
