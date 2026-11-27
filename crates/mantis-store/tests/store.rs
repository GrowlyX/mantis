//! The store through its own front door: a client talking HTTP to a server over SQLite.

use mantis_store::{Api, Client, Db, NewProject, TraceEvent, clean_path, serve};
use serde_json::json;
use std::sync::Arc;

/// A server over a store that lives for the test, and a client of it.
fn store(token: Option<&str>) -> (mantis_store::Server, Client) {
    let server = serve(Arc::new(Db::in_memory().unwrap()), "127.0.0.1:0", token.map(String::from)).unwrap();
    let client = Client::new(&server.url, token.map(String::from));
    (server, client)
}

#[test]
fn a_project_keeps_its_design_and_conversation() {
    let (_server, api) = store(None);
    assert!(api.healthy());
    let made = api.create_project(&NewProject { name: "Sensor node".into(), board: Some(json!({"name": "Sensor node", "parts": {}})), ..Default::default() }).unwrap();
    assert_eq!(made.name, "Sensor node");
    assert_eq!(api.board(&made.id).unwrap().revision, 1);
    assert_eq!(api.chat(&made.id).unwrap(), json!([]));

    assert_eq!(api.put_board(&made.id, &json!({"name": "Sensor node", "parts": {"R1": 1}})).unwrap(), 2);
    api.put_chat(&made.id, &json!([{"User": "add a pull-up"}])).unwrap();
    let board = api.board(&made.id).unwrap();
    assert_eq!((board.revision, &board.data["parts"]["R1"]), (2, &json!(1)));
    assert_eq!(api.chat(&made.id).unwrap()[0]["User"], "add a pull-up");
    assert!(api.put_chat(&made.id, &json!({"not": "turns"})).is_err());

    // A project with no design yet says so rather than handing back an empty one.
    let bare = api.create_project(&NewProject { name: "Empty".into(), ..Default::default() }).unwrap();
    assert!(api.board(&bare.id).unwrap_err().to_string().contains("no design"));
}

#[test]
fn projects_are_listed_newest_first_and_names_do_not_collide() {
    let (_server, api) = store(None);
    let first = api.create_project(&NewProject { name: "Untitled".into(), ..Default::default() }).unwrap();
    let second = api.create_project(&NewProject { name: "Untitled".into(), ..Default::default() }).unwrap();
    assert_eq!(second.name, "Untitled 2");
    std::thread::sleep(std::time::Duration::from_millis(5));
    api.put_board(&first.id, &json!({})).unwrap();
    assert_eq!(api.projects().unwrap().iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Untitled", "Untitled 2"]);

    // Renaming to a name in use takes a number; renaming to its own name keeps it.
    assert_eq!(api.rename_project(&second.id, "Untitled").unwrap().name, "Untitled 2");
    assert_eq!(api.rename_project(&second.id, "Charger").unwrap().name, "Charger");

    api.delete_project(&first.id).unwrap();
    assert_eq!(api.projects().unwrap().len(), 1);
    assert!(api.board(&first.id).unwrap_err().to_string().starts_with("no project"));
    // Its name is free again.
    assert_eq!(api.create_project(&NewProject { name: "Untitled".into(), ..Default::default() }).unwrap().name, "Untitled");
}

#[test]
fn bringing_the_same_folder_in_twice_makes_one_project() {
    let (_server, api) = store(None);
    let new = NewProject { name: "PongPad".into(), board: Some(json!({"name": "PongPad"})), chat: Some(json!([{"User": "hello"}])), source: Some("/Users/x/Mantis/PongPad.mantis".into()) };
    let first = api.create_project(&new).unwrap();
    assert_eq!(api.create_project(&new).unwrap().id, first.id);
    assert_eq!(api.projects().unwrap().len(), 1);
    assert_eq!(api.chat(&first.id).unwrap()[0]["User"], "hello");
    // Deleted, it does not come back the next time the folder is seen.
    api.delete_project(&first.id).unwrap();
    assert!(api.create_project(&new).is_err());
    assert!(api.projects().unwrap().is_empty());
}

#[test]
fn a_trace_only_grows_and_is_read_from_where_it_was_left() {
    let (_server, api) = store(None);
    let p = api.create_project(&NewProject { name: "Traced".into(), ..Default::default() }).unwrap();
    let event = |turn, kind: &str, data| TraceEvent { seq: 0, turn, at: 1, kind: kind.into(), data };
    api.append_trace(&p.id, &[event(1, "text", json!("Adding ")), event(1, "tool_start", json!({"name": "add_part"}))]).unwrap();
    api.append_trace(&p.id, &[event(1, "tool_done", json!({"name": "add_part", "ok": true}))]).unwrap();
    let all = api.trace(&p.id, 0, 100).unwrap();
    assert_eq!(all.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(), ["text", "tool_start", "tool_done"]);
    assert!(all.windows(2).all(|w| w[0].seq < w[1].seq));
    let rest = api.trace(&p.id, all[1].seq, 100).unwrap();
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].data["ok"], true);
}

#[test]
fn memory_is_kept_for_everywhere_and_for_one_project() {
    let (_server, api) = store(None);
    let a = api.create_project(&NewProject { name: "A".into(), ..Default::default() }).unwrap();
    let b = api.create_project(&NewProject { name: "B".into(), ..Default::default() }).unwrap();
    api.remember(None, "Preferred regulator", "AP2112K-3.3 unless more than 600 mA is needed").unwrap();
    api.remember(Some(&a.id), "Display", "2.8 inch ILI9341 on a 14-pin socket").unwrap();
    api.remember(Some(&a.id), "Display", "2.8 inch ILI9341, moved to a 16-pin socket").unwrap();

    let for_a = api.memories(Some(&a.id)).unwrap();
    assert_eq!(for_a.iter().map(|m| (m.project.is_some(), m.name.as_str())).collect::<Vec<_>>(), [(false, "Preferred regulator"), (true, "Display")]);
    assert!(for_a[1].content.contains("16-pin"));
    // Another project sees only what holds everywhere.
    assert_eq!(api.memories(Some(&b.id)).unwrap().len(), 1);
    assert_eq!(api.memories(None).unwrap().len(), 1);

    assert!(api.forget(Some(&a.id), "Display").unwrap());
    assert!(!api.forget(Some(&a.id), "Display").unwrap());
    assert!(api.remember(None, " ", "nameless").is_err());
}

#[test]
fn workspace_files_keep_their_bytes_and_stay_in_their_project() {
    let (_server, api) = store(None);
    let p = api.create_project(&NewProject { name: "Firmware".into(), ..Default::default() }).unwrap();
    let source = "#include <stdio.h>\nint main(void) { return 0; } // 3.3 V \u{b5}C\n";
    let info = api.write_file(&p.id, "firmware/src/main.c", source.as_bytes(), "").unwrap();
    assert_eq!((info.path.as_str(), info.size, info.media_type.as_str()), ("firmware/src/main.c", source.len() as u64, "text/plain"));
    let image: Vec<u8> = (0..=255u8).cycle().take(70_000).collect();
    api.write_file(&p.id, "build/app with spaces.bin", &image, "application/octet-stream").unwrap();

    assert_eq!(api.read_file(&p.id, "firmware/src/main.c").unwrap(), source.as_bytes());
    assert_eq!(api.read_file(&p.id, "build/app with spaces.bin").unwrap(), image);
    assert_eq!(api.files(&p.id).unwrap().iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["build/app with spaces.bin", "firmware/src/main.c"]);

    for outside in ["../other/secret", "/etc/passwd", "a/../../b", ""] {
        assert!(api.write_file(&p.id, outside, b"x", "").is_err(), "{outside:?} was taken");
        assert!(clean_path(outside).is_err());
    }
    assert!(api.read_file(&p.id, "firmware/missing.c").unwrap_err().to_string().starts_with("no file"));
    assert!(api.delete_file(&p.id, "firmware/src/main.c").unwrap());
    assert_eq!(api.files(&p.id).unwrap().len(), 1);
}

#[test]
fn a_server_with_a_token_refuses_a_client_without_it() {
    let (server, with) = store(Some("s3cret"));
    assert!(with.healthy());
    assert!(with.projects().unwrap().is_empty());
    let without = Client::new(&server.url, None);
    let wrong = Client::new(&server.url, Some("guess".into()));
    assert!(!without.healthy() && !wrong.healthy());
    assert!(without.projects().unwrap_err().to_string().contains("token"));
}

#[test]
fn a_store_on_disk_is_there_the_next_time_it_is_opened() {
    let file = std::env::temp_dir().join(format!("mantis-store-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&file);
    let id = {
        let db = Db::open(&file).unwrap();
        let p = db.create_project(&NewProject { name: "Kept".into(), board: Some(json!({"n": 1})), ..Default::default() }).unwrap();
        db.write_file(&p.id, "notes.md", b"# Notes", "").unwrap();
        p.id
    };
    let db = Db::open(&file).unwrap();
    assert_eq!(db.projects().unwrap()[0].name, "Kept");
    assert_eq!(db.board(&id).unwrap().data["n"], 1);
    assert_eq!(db.read_file(&id, "notes.md").unwrap(), b"# Notes");
    for extra in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{extra}", file.display()));
    }
}

#[test]
fn queued_writes_arrive_in_order_and_a_keyed_one_replaces_its_predecessor() {
    let (_server, api) = store(None);
    let p = api.create_project(&NewProject { name: "Queued".into(), board: Some(json!({"n": 0})), ..Default::default() }).unwrap();
    let client: Arc<dyn Api> = Arc::new(api.clone());
    // Hold the writer on its first job so the rest pile up behind it.
    let gate = Arc::new(std::sync::Barrier::new(2));
    let writer = mantis_store::Writer::new(client);
    let held = gate.clone();
    writer.submit(None, move |_| {
        held.wait();
        Ok(())
    });
    for n in 1..=20 {
        let id = p.id.clone();
        writer.submit(Some(format!("board:{id}")), move |api| api.put_board(&id, &json!({"n": n})).map(drop));
    }
    let id = p.id.clone();
    writer.submit(None, move |api| api.put_chat(&id, &json!([{"User": "after the board"}])));
    writer.submit(None, |api| api.board("nobody").map(drop));
    gate.wait();
    assert!(writer.flush(std::time::Duration::from_secs(5)));
    // Twenty saves of one board were one request, and it carried the last of them.
    let board = api.board(&p.id).unwrap();
    assert_eq!((board.revision, &board.data["n"]), (2, &json!(20)));
    assert_eq!(api.chat(&p.id).unwrap()[0]["User"], "after the board");
    assert!(writer.take_failure().unwrap().contains("no project"));
    assert!(writer.take_failure().is_none());
}

#[test]
fn versions_keep_the_files_as_they_were_and_share_what_did_not_change() {
    let (_server, api) = store(None);
    let p = api.create_project(&NewProject { name: "Gearbox".into(), ..Default::default() }).unwrap();
    let files = |gear: &str| -> std::collections::BTreeMap<String, String> { [("mantis.json".to_string(), "{}\n".to_string()), ("parts/gear.json".to_string(), gear.to_string())].into() };
    assert!(api.commit(&p.id, "  ", &files("a")).unwrap_err().to_string().contains("message"));
    let one = api.commit(&p.id, "First gear", &files("{\"teeth\": 20}")).unwrap();
    assert_eq!((one.number, one.files), (1, 2));
    assert!(api.commit(&p.id, "Again", &files("{\"teeth\": 20}")).unwrap_err().to_string().contains("nothing has changed since version 1"));
    let two = api.commit(&p.id, "More teeth", &files("{\"teeth\": 24}")).unwrap();
    assert_eq!(two.number, 2);
    let list = api.revisions(&p.id).unwrap();
    assert_eq!(list.iter().map(|r| (r.number, r.message.as_str())).collect::<Vec<_>>(), [(2, "More teeth"), (1, "First gear")]);
    assert_eq!(api.revision_files(&p.id, 1).unwrap()["parts/gear.json"], "{\"teeth\": 20}");
    assert_eq!(api.revision_files(&p.id, 2).unwrap()["parts/gear.json"], "{\"teeth\": 24}");
    assert!(api.revision_files(&p.id, 9).unwrap_err().to_string().contains("no version 9"));
    assert!(api.commit(&p.id, "Escape", &[("../x".to_string(), String::new())].into()).is_err());
}
