use std::{
    io::{self, Read},
    path::PathBuf,
};
use whisperbook_conductor::{artifact::Store, protocol, BookCommand, Conductor, Error, Result};
fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(2);
    }
}
fn run() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let mut db = PathBuf::from("conductor.db");
    let mut store = None;
    let mut command = None;
    let mut positional = vec![];
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--db" | "--store" => {
                let option = &args[i];
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| Error::domain("usage", "missing option value"))?;
                if option == "--db" {
                    db = PathBuf::from(value);
                } else {
                    store = Some(Store::new(value));
                }
            }
            "describe" | "execute" | "command" | "observe" | "work" | "call" => {
                if command.replace(args[i].clone()).is_some() {
                    return Err(Error::domain("usage", "multiple commands"));
                }
            }
            _ => positional.push(args[i].clone()),
        }
        i += 1;
    }
    match command.as_deref(){
        Some("describe")=>println!("{}",protocol::describe()),
        Some("execute")=>{let inv:protocol::Invocation=serde_json::from_str(&stdin()?)?;for event in protocol::execute(&inv,store.as_ref().ok_or_else(||Error::domain("usage","execute requires --store"))?){println!("{event}");}},
        Some("call")=>{let req:serde_json::Value=serde_json::from_str(&stdin()?)?;let bounded=matches!(req["action"].as_str(),Some("head"|"page"|"command_bounded"));let result=whisperbook_conductor::ffi::dispatch(db.to_str().ok_or_else(||Error::domain("usage","non-UTF-8 database path"))?,req);let response=match result{Ok(result)=>serde_json::json!({"ok":true,"result":result}),Err(e)=>serde_json::json!({"ok":false,"error":e.json()})};let encoded=if bounded{String::from_utf8(whisperbook_conductor::artifact::canonical(&response)?).map_err(|_|Error::domain("invalid_json","canonical JSON must be UTF-8"))?}else{response.to_string()};println!("{encoded}");},
        Some(op)=>{let mut authority=if let Some(store)=store{Conductor::open_with_store(db,store)?}else{Conductor::open(db)?};match op{
            "command"=>{let cmd:BookCommand=serde_json::from_str(&stdin()?)?;println!("{}",serde_json::to_string(&authority.command(cmd)?)?);},
            "observe"=>{let book=positional.first().ok_or_else(||Error::domain("usage","observe BOOK [CURSOR]"))?;let cursor=positional.get(1).map(|s|s.parse::<u64>()).transpose().map_err(|_|Error::domain("usage","invalid cursor"))?.unwrap_or(0);println!("{}",serde_json::to_string(&authority.observe(book,cursor)?)?);},
            "work"=>{println!("{}",authority.work(positional.first().ok_or_else(||Error::domain("usage","work BOOK"))?)?);},_=>unreachable!(),
        }},
        None=>return Err(Error::domain("usage","describe | execute --store DIR | command --db DB --store DIR | observe BOOK [CURSOR] | work BOOK | call (forget_book and referenced_digests go through call)")),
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
