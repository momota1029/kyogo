// Compile this probe against Kyogo e4e8349, which supports k1 and k2.
use std::{env, process::ExitCode};

use kyogo::{Blob, Error, Event, EventKind, Store};

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let store = Store::new(args.next().expect("repository"));
    let result = match args.next().expect("action").to_str().unwrap() {
        "verify" => store.verify().map(|inventory| {
            for id in inventory.heads("synthetic-group") {
                println!("{id}");
            }
        }),
        "read" => store.read(
            "93b8b2fa4f94a9f5b0d51ab44ab18a3c4844403bb506281f98f95fd617230827".parse().unwrap()
        ).map(|record| println!("{record:?}")),
        "blob" => store.put_blob(&Blob("written by frozen reader".into())).map(|id| println!("{id}")),
        "commit" => store.commit(&Event {
            kind: EventKind::Update,
            target: "frozen-writer".into(),
            operation_id: "frozen-operation".into(),
            parents: Default::default(),
            bodies: Default::default(),
        }, &[]).map(|id| println!("{id}")),
        _ => panic!("unknown action"),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error @ Error::Unsupported { .. }) => {
            eprintln!("{error}");
            ExitCode::from(4)
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(2)
        }
    }
}
