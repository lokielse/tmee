//! A test harness that services the main queue, which libtest's main thread never does. The tests
//! run in order on a worker thread. Knows libtest's name filter, `--skip`, `--ignored` and
//! `--include-ignored`.

use std::panic::catch_unwind;

unsafe extern "C" {
    fn dispatch_main() -> !;
}

/// Runs `tests` (name, ignored, function) and exits the process.
pub fn run(tests: &'static [(&'static str, bool, fn())]) -> ! {
    let (mut only_ignored, mut include_ignored, mut filter, mut skip) = (false, false, None, Vec::new());
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--ignored" => only_ignored = true,
            "--include-ignored" => include_ignored = true,
            "--skip" => skip.extend(args.next()),
            a if a.starts_with('-') => {}
            _ => filter = Some(arg),
        }
    }

    std::thread::spawn(move || {
        let selected: Vec<_> = tests
            .iter()
            .filter(|(name, _, _)| filter.as_ref().is_none_or(|f| name.contains(f.as_str())))
            .filter(|(name, _, _)| !skip.iter().any(|s| name.contains(s.as_str())))
            .collect();
        println!("\nrunning {} tests", selected.len());
        let (mut passed, mut failed, mut ignored) = (0, Vec::new(), 0);
        for (name, is_ignored, test) in selected {
            if (*is_ignored && !include_ignored && !only_ignored) || (!is_ignored && only_ignored) {
                println!("test {name} ... ignored");
                ignored += 1;
            } else if catch_unwind(test).is_ok() {
                println!("test {name} ... ok");
                passed += 1;
            } else {
                println!("test {name} ... FAILED");
                failed.push(*name);
            }
        }
        let result = if failed.is_empty() { "ok" } else { "FAILED" };
        if !failed.is_empty() {
            println!("\nfailures:\n    {}", failed.join("\n    "));
        }
        println!("\ntest result: {result}. {passed} passed; {} failed; {ignored} ignored\n", failed.len());
        std::process::exit(if failed.is_empty() { 0 } else { 101 });
    });
    // SAFETY: services the main queue; the worker thread exits the process when the tests are done.
    unsafe { dispatch_main() }
}
