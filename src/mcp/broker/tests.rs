//! Broker transport and lifetime tests using unique synthetic vault records.
//!
//! PATH: src/mcp/broker/tests.rs
//! CONSUMED BY: cargo test --lib mcp::broker
use super::*;
use crate::control::{self, Command};
use rmcp::model::JsonObject;
use std::thread;

// Keep independent native vault fixture lifetimes disjoint. Simultaneous
// contenders *within* a fixture still race on real Windows pipes.
pub(super) static VAULT_FIXTURE: std::sync::Mutex<()> = std::sync::Mutex::new(());
struct Fixture(String);
impl Fixture {
    fn new() -> Self {
        Self(format!("KineticPDF/TestOnly/{}", getrandom::u64().unwrap()))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        use windows_sys::Win32::Security::Credentials::*;
        let key: Vec<u16> = self.0.encode_utf16().chain(Some(0)).collect();
        unsafe {
            CredDeleteW(key.as_ptr(), CRED_TYPE_GENERIC, 0);
        }
    }
}
#[test]
fn simultaneous_enable_takeover_disable_and_offline_management() {
    let _guard = VAULT_FIXTURE.lock().unwrap_or_else(|p| p.into_inner());
    let group = Fixture::new();
    let gate = Arc::new(std::sync::Barrier::new(2));
    let make = |id: &str| {
        let name = group.0.clone();
        let id = id.to_owned();
        let gate = gate.clone();
        thread::spawn(move || {
            let (client, _inbox) = control::channel(|| {});
            gate.wait();
            Server::start_in(client, id, name).unwrap()
        })
    };
    let a = make("a");
    let b = make("b");
    let a = a.join().unwrap();
    let b = b.join().unwrap();
    assert_eq!(a.url(), b.url());
    runtime().unwrap().block_on(async {
        let ep = Endpoint::new(&group.0).unwrap();
        let mut pipe = connect(&ep).await.unwrap();
        let join = Hello::Join { version: "incompatible".into(), id: "not-registered".into(), callback: 0 };
        write(&mut pipe, &join, SMALL).await.unwrap();
        let refused: Result<Welcome, String> = read(&mut pipe, SMALL).await.unwrap();
        assert!(refused.is_err_and(|e| e.contains("Update")));
    });
    let profile = vault::load(&group.0).unwrap().unwrap();
    manage_in(&group.0, Action::Rotate).unwrap();
    assert!(vault::load(&group.0).unwrap().unwrap().bearer != profile.bearer);
    drop(a);
    thread::sleep(Duration::from_millis(350));
    assert!(b.running(), "{}", b.status());
    manage_in(&group.0, Action::Revoke).unwrap();
    assert!(vault::load(&group.0).unwrap().unwrap().bearer.is_none());
    drop(b);
    thread::sleep(Duration::from_millis(150));
    assert!(std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, profile.port)).is_err());
    manage_in(&group.0, Action::Rotate).unwrap();
    assert_eq!(vault::load(&group.0).unwrap().unwrap().port, profile.port);
}
#[test]
fn separate_process_exit_releases_election_and_port_for_the_enabled_peer() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command as Process, Stdio};
    let _guard = VAULT_FIXTURE.lock().unwrap_or_else(|p| p.into_inner());
    let group = Fixture::new();
    let number = group.0.strip_prefix("KineticPDF/TestOnly/").unwrap();
    let mut child = Process::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "mcp::broker::tests::subprocess_owner", "--nocapture"])
        .env("KINETIC_MCP_CHILD_TEST_NUMBER", number)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let output = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if let Some((_, url)) = line.split_once("BROKER_TEST_READY ") {
                let _ = tx.send(url.to_owned());
                break;
            }
        }
    });
    let url = rx.recv_timeout(Duration::from_secs(8)).unwrap();
    let (client, _inbox) = control::channel(|| {});
    let survivor = Server::start_in(client, "survivor".into(), group.0.clone()).unwrap();
    assert_eq!(url, survivor.url());
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    // Wait for a successful authenticated management exchange in the survivor.
    thread::sleep(Duration::from_millis(400));
    assert!(survivor.running(), "{}", survivor.status());
    let profile = vault::load(&group.0).unwrap().unwrap();
    assert!(std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, profile.port)).is_ok());
    manage_in(&group.0, Action::Rotate).unwrap();
    assert!(vault::load(&group.0).unwrap().unwrap().bearer != profile.bearer);
}

#[test]
#[ignore = "Run by separate_process_exit_releases_election_and_port_for_the_enabled_peer"]
fn subprocess_owner() {
    use std::io::{Read, Write};
    let Ok(number) = std::env::var("KINETIC_MCP_CHILD_TEST_NUMBER") else {
        return;
    };
    let number = number.parse::<u64>().unwrap();
    let (client, _inbox) = control::channel(|| {});
    let server = Server::start_in(client, "child".into(), format!("KineticPDF/TestOnly/{number}")).unwrap();
    println!("BROKER_TEST_READY {}", server.url());
    std::io::stdout().flush().unwrap();
    let _ = std::io::stdin().read(&mut [0]);
    std::process::exit(0); // simulate termination without running any Server destructors
}

#[test]
fn occupied_port_refuses_access_without_switching_url() {
    let _guard = VAULT_FIXTURE.lock().unwrap_or_else(|p| p.into_inner());
    let group = Fixture::new();
    manage_in(&group.0, Action::Rotate).unwrap();
    let profile = vault::load(&group.0).unwrap().unwrap();
    let _occupant = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, profile.port)).unwrap();
    let (client, _inbox) = control::channel(|| {});
    let error = Server::start_in(client, "window".into(), group.0.clone()).err().unwrap();
    assert!(error.contains("exclusively bind") && error.contains("rotate"));
    assert_eq!(vault::load(&group.0).unwrap().unwrap().port, profile.port);
}
#[test]
fn mismatched_callback_replies_are_not_delivered() {
    let grant = registry::Grant { term: 2, number: 3 };
    let call = Call::new(grant, 1, 5, Op::Inspect);
    let mut answer = Answer { grant, nonce: 5, result: Ok(Payload::Ack) };
    assert!(answer.matches(&call));
    answer.nonce += 1;
    assert!(!answer.matches(&call));
    answer.nonce = 5;
    answer.grant.term += 1;
    assert!(!answer.matches(&call));
}
#[test]
fn remote_epoch_fence_and_disable_cancel_already_queued_work() {
    let _guard = VAULT_FIXTURE.lock().unwrap_or_else(|p| p.into_inner());
    let group = Fixture::new();
    runtime().unwrap().block_on(async {
        let (client, inbox) = control::channel(|| {});
        let window = Arc::new(Window::new("window".into(), client));
        let ep = Endpoint::new(&window::callback_name(&group.0, 42)).unwrap();
        let server = ep.create(true).unwrap();
        let owner = Arc::new(Owner::new(group.0.clone(), 91, None));
        let (grant, epoch) = owner.register(window.id.clone(), owner.remote(42).unwrap()).unwrap();
        window.bind(grant, epoch).unwrap();
        let stale = Call::new(registry::Grant { term: 90, number: grant.number }, epoch, 3, Op::Inspect);
        assert!(window.execute(stale, CancellationToken::new()).await.is_err());
        let mut expired = Call::new(grant, epoch, 4, Op::Inspect);
        expired.expires_ms = 0;
        assert!(window.execute(expired, CancellationToken::new()).await.is_err());
        let _callback = tokio::spawn(window::callbacks(ep, server, window.clone()));
        let mut p = vault::Profile::empty(47999);
        p.rotate().unwrap();
        vault::store(&group.0, &p).unwrap();
        for epoch in [1, 2] {
            let owner2 = owner.clone();
            let task = tokio::spawn(async move {
                owner2
                    .run(
                        epoch,
                        None,
                        None,
                        Op::Tool { name: "kinetic_inspect".into(), args: JsonObject::new() },
                        &CancellationToken::new(),
                    )
                    .await
            });
            let envelope = timeout(Duration::from_secs(2), async {
                loop {
                    if let Some(e) = inbox.next() {
                        break e;
                    }
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            assert!(matches!(envelope.request.command, Command::Inspect));
            assert!(envelope.can_start());
            if epoch == 1 {
                owner.manage(Action::Rotate).await.unwrap();
            } else {
                window.clear(true);
            }
            assert!(!envelope.can_start());
            drop(envelope);
            let _ = task.await;
        }
        assert!(inbox.next().is_none());
    });
}
