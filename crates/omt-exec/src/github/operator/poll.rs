//! A desktop keeps at most one in-memory socket for status lookups. Stop and
//! ledger updates never wait on this socket and are never replayed here.
use super::*;
use omt_client::{Client, Descriptor, EnrollOptions};
use std::path::Path;
use std::sync::Mutex;

struct Reader {
    runtime: PathBuf,
    daemon: Descriptor,
    home: String,
    path: PathBuf,
    client: Client,
}

fn descriptor(rt: &Path) -> Result<Descriptor> {
    omt_client::read_descriptor(rt)
        .filter(|d| omt_client::pid_live(d.pid))
        .ok_or_else(|| Problem::new("IO", "无法连接到所选工作区的 daemon"))
}

fn same_daemon(a: &Descriptor, b: &Descriptor) -> bool {
    a.generation == b.generation
        && a.pid == b.pid
        && a.endpoint == b.endpoint
        && a.boot_token == b.boot_token
}

impl Reader {
    fn open(rt: &Path, daemon: Descriptor, home: &str) -> Result<Self> {
        let mut client = DaemonLink::desktop_client(&daemon)
            .map_err(|_| Problem::new("IO", "无法连接到所选工作区的 daemon"))?;
        let grant = client
            .enroll_with_homes(
                &EnrollOptions {
                    kind: "desktop".into(),
                    name: Some("omt-github-status".into()),
                    operations: Some(vec!["github".into()]),
                    ..Default::default()
                },
                &[home.to_owned()],
            )
            .map_err(|p| daemon_problem("handshake/request", p))?;
        let mut homes = grant["homes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|h| h["homeId"] == home);
        let selected = homes
            .next()
            .ok_or_else(|| Problem::new("NOT_FOUND", "找不到所选工作区"))?;
        if homes.next().is_some() {
            return Err(omt_domain::error::ambiguous_home_id());
        }
        let path = selected["path"]
            .as_str()
            .and_then(|p| Path::new(p).canonicalize().ok())
            .ok_or_else(|| conflict("工作区路径已变化"))?;
        Ok(Self {
            runtime: rt.into(),
            daemon,
            home: home.into(),
            path,
            client,
        })
    }

    fn lookup(&mut self, id: &str) -> Result<Value> {
        self.client
            .call(
                "github/state",
                json!({"homeId":self.home,"previewId":id,"lookupOnly":true}),
            )
            .map_err(|p| daemon_problem("github/state", p))
    }
}

fn lookup(slot: &mut Option<Reader>, rt: &Path, home: &str, id: &str) -> Result<Value> {
    let daemon = descriptor(rt)?;
    let mut reader = match slot.take() {
        Some(r)
            if r.runtime == rt
                && r.home == home
                && same_daemon(&r.daemon, &daemon)
                && r.path.canonicalize().as_ref().ok() == Some(&r.path) =>
        {
            r
        }
        _ => Reader::open(rt, daemon, home)?,
    };
    let state = match reader.lookup(id) {
        Err(e)
            if omt_client::is_unknown_credential(&e)
                || (e.code == "IO"
                    && e.details.as_ref().is_some_and(|d| d["transport"] == true)) =>
        {
            let fresh = Reader::open(rt, descriptor(rt)?, home)?;
            if fresh.path != reader.path {
                return Err(conflict("工作区路径已变化，请重新选择工作区"));
            }
            reader = fresh;
            reader.lookup(id)?
        }
        result => result?,
    };
    if state["homeId"] != home || !same_daemon(&reader.daemon, &descriptor(rt)?) {
        return Err(conflict("工作区或 daemon 已变化，请刷新派工状态"));
    }
    *slot = Some(reader);
    Ok(state)
}

pub(super) fn status(ctx: &local::Ctx, args: &Value) -> Result<Value> {
    static READER: Mutex<Option<Reader>> = Mutex::new(None);
    let home = required(args, "homeId")?;
    let id = required(args, "previewId")?;
    let rt = &ctx.runtime_dir;
    let (state, path, daemon) = {
        let mut slot = READER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = lookup(&mut slot, rt, home, id)?;
        let reader = slot.as_ref().expect("successful lookup retains its reader");
        (state, reader.path.clone(), reader.daemon.clone())
    };
    dispatch::status(rt, home, id, &state, false, |params| {
        // Only a missing supervisor can require a ledger change during a
        // status poll. Revalidate the target on a separate, fresh connection.
        let mut session = Session::open(ctx, args)?;
        if session.path.canonicalize().ok().as_ref() != Some(&path)
            || !same_daemon(&daemon, &descriptor(rt)?)
        {
            return Err(conflict("工作区或 daemon 已变化，请刷新派工状态"));
        }
        session.rpc("github/attempt", params)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::time::Duration;

    #[test]
    fn desktop_reuses_only_the_selected_home_and_generation_and_retries_only_lookup() {
        let root = tempfile::tempdir().unwrap();
        let rt = root.path();
        let socket = rt.join("poll.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let publish = |generation: i64| {
            std::fs::write(
                omt_client::descriptor_path(rt),
                json!({"schemaVersion":1,"pid":std::process::id(),"endpoint":socket,
                    "generation":generation,"bootToken":"fixture"})
                .to_string(),
            )
            .unwrap();
        };
        let id = "1".repeat(24);
        let homes = rt.to_owned();
        let daemon = std::thread::spawn(move || {
            // Each row requires a separate scoped enrollment. Close the
            // third socket before its read response to force a reconnect.
            for (index, (home, reads)) in
                [("h_a", 2), ("h_b", 1), ("h_b", 1), ("h_b", 1), ("h_c", 0)]
                    .into_iter()
                    .enumerate()
            {
                let mut stream = BufReader::new(listener.accept().unwrap().0);
                stream
                    .get_ref()
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut exchange = |handshake: bool| {
                    let mut line = String::new();
                    stream.read_line(&mut line).unwrap();
                    let request: Value = serde_json::from_str(&line).unwrap();
                    let params = &request["params"];
                    let result = if handshake {
                        assert_eq!(request["method"], "handshake/request");
                        assert_eq!(
                            params["requestedScopes"],
                            json!({"homes":[home],"operations":["github"]})
                        );
                        let row = json!({"homeId":home,"path":homes});
                        let rows = if home == "h_c" {
                            json!([row, row])
                        } else {
                            json!([row])
                        };
                        json!({"homes":rows,"credential":{"token":"test"}})
                    } else {
                        assert_eq!(request["method"], "github/state");
                        assert_eq!(params["homeId"], home);
                        assert_eq!(params["lookupOnly"], true);
                        if index == 2 {
                            return;
                        }
                        json!({"homeId":home,"connection":index})
                    };
                    writeln!(
                        stream.get_mut(),
                        "{}",
                        json!({"id":request["id"],"result":result})
                    )
                    .unwrap();
                };
                exchange(true);
                for _ in 0..reads {
                    exchange(false);
                }
            }
        });
        let mut slot = None;
        publish(1);
        for (home, connection) in [("h_a", 0), ("h_a", 0), ("h_b", 1)] {
            assert_eq!(
                lookup(&mut slot, rt, home, &id).unwrap()["connection"],
                connection
            );
        }
        publish(2);
        assert_eq!(lookup(&mut slot, rt, "h_b", &id).unwrap()["connection"], 3);
        assert_eq!(
            lookup(&mut slot, rt, "h_c", &id).unwrap_err(),
            omt_domain::error::ambiguous_home_id()
        );
        assert!(slot.is_none());
        daemon.join().unwrap();
    }
}
