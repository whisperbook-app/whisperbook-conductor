use std::{
    io::{self, Read},
    path::PathBuf,
};
use whisperbook_conductor::{artifact::Store, protocol, BookCommand, Conductor, Error, Result};

fn main() {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    // Delegate uniform Contracts v2.0 processor subcommands directly to whisperbook-wire.
    if matches!(
        args.first().map(String::as_str),
        Some("describe" | "execute")
    ) {
        let code = whisperbook_wire::run_cli(
            &args,
            io::stdin().lock(),
            io::stdout().lock(),
            io::stderr().lock(),
            || Ok(protocol::describe()),
            protocol::handle_execution,
        );
        std::process::exit(code);
    }

    if let Err(error) = run(&args) {
        eprintln!("{error}");
        std::process::exit(2);
    }
}

fn run(args: &[String]) -> Result<()> {
    let mut db = PathBuf::from("conductor.db");
    let mut store = None;
    let mut retain_undo_takes: Option<u64> = None;
    let mut command = None;
    let mut positional = vec![];
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--db" | "--store" | "--retain-undo-takes" => {
                let option = &args[i];
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| Error::domain("usage", "missing option value"))?;
                match option.as_str() {
                    "--db" => db = PathBuf::from(value),
                    "--store" => store = Some(Store::new(value)),
                    "--retain-undo-takes" => {
                        retain_undo_takes =
                            Some(value.parse::<u64>().map_err(|_| {
                                Error::domain("usage", "invalid retain-undo-takes")
                            })?);
                    }
                    _ => unreachable!(),
                }
            }
            "command" | "observe" | "work" | "call" | "compact-book" => {
                if command.replace(args[i].clone()).is_some() {
                    return Err(Error::domain("usage", "multiple commands"));
                }
            }
            _ => positional.push(args[i].clone()),
        }
        i += 1;
    }

    match command.as_deref() {
        Some("call") => {
            let req: serde_json::Value = whisperbook_wire::from_str_strict(&stdin()?)?;
            let bounded = matches!(
                req["action"].as_str(),
                Some("head" | "page" | "command_bounded")
            );
            let result = whisperbook_conductor::ffi::dispatch(
                db.to_str()
                    .ok_or_else(|| Error::domain("usage", "non-UTF-8 database path"))?,
                req,
            );
            let response = match result {
                Ok(result) => serde_json::json!({"ok": true, "result": result}),
                Err(e) => serde_json::json!({"ok": false, "error": e.json()}),
            };
            let encoded = if bounded {
                String::from_utf8(whisperbook_conductor::artifact::canonical(&response)?)
                    .map_err(|_| Error::domain("invalid_json", "canonical JSON must be UTF-8"))?
            } else {
                response.to_string()
            };
            println!("{encoded}");
        }
        Some(op) => {
            let mut authority = if let Some(store) = store {
                Conductor::open_with_store(db, store)?
            } else {
                Conductor::open(db)?
            };
            match op {
                "command" => {
                    let cmd: BookCommand = whisperbook_wire::from_str_strict(&stdin()?)?;
                    println!("{}", serde_json::to_string(&authority.command(cmd)?)?);
                }
                "observe" => {
                    let book = positional
                        .first()
                        .ok_or_else(|| Error::domain("usage", "observe BOOK [CURSOR]"))?;
                    let cursor = positional
                        .get(1)
                        .map(|s| s.parse::<u64>())
                        .transpose()
                        .map_err(|_| Error::domain("usage", "invalid cursor"))?
                        .unwrap_or(0);
                    println!(
                        "{}",
                        serde_json::to_string(&authority.observe(book, cursor)?)?
                    );
                }
                "work" => {
                    let book = positional
                        .first()
                        .ok_or_else(|| Error::domain("usage", "work BOOK"))?;
                    println!("{}", authority.work(book)?);
                }
                "compact-book" => {
                    let book = positional
                        .first()
                        .ok_or_else(|| Error::domain("usage", "compact-book BOOK"))?;
                    println!("{}", authority.compact_book(book, retain_undo_takes)?);
                }
                _ => unreachable!(),
            }
        }
        None => {
            return Err(Error::domain(
                "usage",
                "describe | execute --store DIR | call --db DB | command --db DB [--store DIR] | observe --db DB BOOK [CURSOR] | work --db DB BOOK | compact-book --db DB BOOK [--retain-undo-takes N]",
            ));
        }
    }
    Ok(())
}

fn stdin() -> Result<String> {
    let limit = whisperbook_conductor::ffi::MAX_INPUT_BYTES;
    let mut bytes = Vec::new();
    io::stdin()
        .take((limit as u64).saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(Error::domain(
            "resource_exhausted",
            format!("stdin exceeds {limit} bytes"),
        ));
    }
    String::from_utf8(bytes).map_err(|_| Error::domain("invalid_request", "stdin must be UTF-8"))
}
