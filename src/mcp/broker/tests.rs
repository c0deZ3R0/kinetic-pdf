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
fn eventually(mut ok:impl FnMut()->bool){
    let end=std::time::Instant::now()+Duration::from_secs(5);
    while !ok(){assert!(std::time::Instant::now()<end,"broker condition did not become true");thread::yield_now();}
}
struct Fixture(String);
impl Fixture {
    fn new() -> Self {
        Self(format!("KineticPDF/TestOnly/{}", getrandom::u64().unwrap()))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        use windows_sys::Win32::Security::Credentials::*;
        for name in [self.0.clone(), format!("{}/status",self.0)] {
            let key:Vec<u16>=name.encode_utf16().chain(Some(0)).collect();
            // SAFETY: exact, NUL-terminated synthetic target owned by this fixture.
            let ok=unsafe {CredDeleteW(key.as_ptr(),CRED_TYPE_GENERIC,0)};
            if ok==0 && io::Error::last_os_error().raw_os_error()!=Some(1168){eprintln!("Synthetic broker credential cleanup failed");}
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
        let (mut pipe,_pin) = connect(&ep).await.unwrap();
        let join = Hello::Join { version: "incompatible".into(), id: "not-registered".into(), callback: 0, consent:Default::default() };
        write(&mut pipe, &join, SMALL).await.unwrap();
        let refused: Result<Welcome, String> = read(&mut pipe, SMALL).await.unwrap();
        assert!(refused.is_err_and(|e| e.contains("Update")));
    });
    let profile = vault::load(&group.0).unwrap().unwrap();
    manage_in(&group.0, Action::Rotate).unwrap();
    assert!(vault::load(&group.0).unwrap().unwrap().bearer != profile.bearer);
    drop(a);
    eventually(|| b.running() && manage_in(&group.0,Action::Revoke).is_ok());
    assert!(vault::load(&group.0).unwrap().unwrap().bearer.is_none());
    drop(b);
    eventually(||std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST,profile.port)).is_err());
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
    let profile = vault::load(&group.0).unwrap().unwrap();
    eventually(||survivor.running() && std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST,profile.port)).is_ok());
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
fn raw_image_chunks_require_authentication_and_reach_only_the_named_window() {
    let _guard = VAULT_FIXTURE.lock().unwrap_or_else(|p| p.into_inner());
    let group = Fixture::new();
    let (client, local) = control::channel(|| {});
    let owner = Server::start_in(client, "first".into(), group.0.clone()).unwrap();
    let (client, remote) = control::channel(|| {});
    let _peer = Server::start_in(client, "second".into(), group.0.clone()).unwrap();
    let url = owner.url().replace("/mcp", "/image-chunk");
    let profile = vault::load(&group.0).unwrap().unwrap();
    let auth = format!("Bearer {}", profile.bearer.unwrap().as_str());
    let meta = serde_json::json!({"window_id":"second", "target":{"instance":"second", "generation":1,
        "revision":{"file":"test","arrangement":0,"edits":0}}, "offset":0, "total_bytes":1048576}).to_string();
    let request = || ureq::post(url.as_str()).header("Content-Type", "application/octet-stream").header("Kinetic-Upload", meta.as_str());
    assert!(matches!(request().send(&[1u8][..]), Err(ureq::Error::StatusCode(401))));
    assert!(matches!(request().header("Authorization", auth.as_str()).header("Origin", "https://example.org").send(&[1u8][..]), Err(ureq::Error::StatusCode(403))));
    assert!(matches!(request().header("Authorization", auth.as_str()).send(vec![1u8; 1048577].as_slice()), Err(ureq::Error::StatusCode(413))));
    thread::scope(|scope| {
        let send = scope.spawn(|| request().header("Authorization", auth.as_str()).send(vec![0xfeu8; 1048576].as_slice()).unwrap());
        let end = std::time::Instant::now() + Duration::from_secs(5);
        let envelope = loop {
            if let Some(e) = remote.next() { break e; }
            assert!(std::time::Instant::now() < end, "chunk did not arrive");
            thread::sleep(Duration::from_millis(2));
        };
        assert!(envelope.can_start());
        let Command::Content { request: control::content::Request::UploadImage { bytes, .. } } = &envelope.request.command else { panic!("wrong command") };
        assert_eq!(bytes, &vec![0xfe; 1048576]);
        envelope.finish(Err(control::Error::new(control::ErrorCode::Cancelled, "fixture")));
        assert_eq!(send.join().unwrap().status(), 200);
    });
    assert!(local.next().is_none() && remote.next().is_none());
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
fn successor_and_offline_manager_retire_an_envelope_before_the_old_peer_observes_disconnect(){
    let _guard=VAULT_FIXTURE.lock().unwrap_or_else(|p|p.into_inner());
    for takeover in [false,true] {
        let group=Fixture::new();manage_in(&group.0,Action::Rotate).unwrap();
        runtime().unwrap().block_on(async {
            let profile=vault::load(&group.0).unwrap().unwrap();
            let owner=Owner::new(group.0.clone(),71,profile.port,profile.bearer).unwrap();
            let notified=Arc::new(tokio::sync::Notify::new());let wake=notified.clone();
            let (client,inbox)=control::channel(move||wake.notify_one());
            let window=Arc::new(Window::new("lagging".into(),client));
            let (grant,epoch)=owner.register("lagging".into(),Route::Local(window.clone())).unwrap();
            window.bind(grant,epoch).unwrap();
            let mut call=Call::new(grant,epoch,1,Op::Tool{name:"kinetic_inspect".into(),args:JsonObject::new()});
            call.lease=vault::Status::load(&group.0).unwrap().unwrap().lease;
            let pending=tokio::spawn(async move{window.execute(call,CancellationToken::new()).await});
            timeout(Duration::from_secs(2),notified.notified()).await.unwrap();
            let queued=inbox.next().unwrap();assert!(queued.can_start());
            drop(owner);assert!(queued.can_start(),"peer has deliberately not observed EOF");
            let target=group.0.clone();tokio::task::spawn_blocking(move||{
                let (client,_inbox)=control::channel(||{});
                let _new=takeover.then(||Server::start_in(client,"successor".into(),target.clone()).unwrap());
                manage_in(&target,Action::Rotate).unwrap();
            }).await.unwrap();
            assert!(!queued.can_start(),"management succeeded but a previous term could still edit");
            drop(queued);let _=pending.await;
        });
    }
}
#[test]
fn real_join_waiting_for_ack_cannot_be_selected_or_activated_after_rotate(){
    let _guard=VAULT_FIXTURE.lock().unwrap_or_else(|p|p.into_inner());
    let group=Fixture::new();runtime().unwrap().block_on(async {
        let owner=Arc::new(Owner::new(group.0.clone(),31,47811,None).unwrap());
        let ep=Endpoint::new(&group.0).unwrap();let pipe=ep.create(true).unwrap();
        let (mut peer,_process)=connect(&ep).await.unwrap();pipe.connect().await.unwrap();let identity=ep.verify_client(&pipe).unwrap();
        let task=tokio::spawn(connection(owner.clone(),pipe,identity,47811));
        write(&mut peer,&Hello::Join{version:version().into(),id:"pending".into(),callback:1,consent:Default::default()},SMALL).await.unwrap();
        let welcome:Result<Welcome,String>=read(&mut peer,SMALL).await.unwrap();let (epoch,id)=(welcome.unwrap().epoch,"pending");
        assert!(owner.members(epoch).unwrap().1.is_empty());
        owner.manage(Action::Rotate).await.unwrap();peer.write_u8(1).await.unwrap();task.await.unwrap().unwrap();
        assert!(peer.read_u8().await.is_err());assert!(!owner.members(epoch+1).unwrap().1.contains(&id.to_string()));
    });
}
#[test]
fn listing_refuses_membership_aba_outside_the_requested_page(){
    let _guard=VAULT_FIXTURE.lock().unwrap_or_else(|p|p.into_inner());
    let group=Fixture::new();runtime().unwrap().block_on(async {
        let owner=Arc::new(Owner::new(group.0.clone(),31,47811,None).unwrap());
        let ready=Arc::new(tokio::sync::Notify::new());let wake=ready.clone();
        let (client,inbox)=control::channel(move||wake.notify_one());let w=Arc::new(Window::new("a".into(),client));
        let (a,epoch)=owner.register("a".into(),Route::Local(w.clone())).unwrap();w.bind(a,epoch).unwrap();
        let other=owner.register("b".into(),Route::Local(w.clone())).unwrap().0;
        let handler=routing::RouterHandler{owner:owner.clone()};let args=serde_json::from_value(serde_json::json!({"limit":1})).unwrap();
        let list=tokio::spawn(async move{handler.list(epoch,args,&CancellationToken::new()).await});
        timeout(Duration::from_secs(1),ready.notified()).await.unwrap();let held=inbox.next().unwrap();
        owner.remove("b",other);owner.register("b".into(),Route::Local(w)).unwrap();
        held.finish(Err(control::Error::new(control::ErrorCode::QueueFull,"busy UI")));
        let rmcp::model::CallToolResponse::Complete(r)=list.await.unwrap().unwrap() else{panic!()};
        assert_eq!(r.structured_content.unwrap()["error"]["code"],"busy");
    });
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
fn standing_withdrawal_fences_a_held_command_even_before_window_notification(){
    let _guard=VAULT_FIXTURE.lock().unwrap_or_else(|p|p.into_inner());
    let group=Fixture::new();manage_in(&group.0,Action::EveryWindow).unwrap();
    runtime().unwrap().block_on(async {
        let prior=vault::Status::load(&group.0).unwrap().unwrap();
        let profile=vault::load(&group.0).unwrap().unwrap();
        let owner=Arc::new(Owner::with_consent(group.0.clone(),47,prior.port,profile.bearer,prior.consent).unwrap());
        let ready=Arc::new(tokio::sync::Notify::new());let wake=ready.clone();
        let (client,inbox)=control::channel(move||wake.notify_one());
        let w=Arc::new(Window::new("old".into(),client));let (g,e)=owner.register(w.id.clone(),Route::Local(w.clone())).unwrap();w.bind(g,e).unwrap();
        let other=owner.clone();let t=tokio::spawn(async move{other.run(e,None,None,Op::Inspect,&CancellationToken::new()).await});
        timeout(Duration::from_secs(2),ready.notified()).await.unwrap();let held=inbox.next().unwrap();assert!(held.can_start());
        owner.manage(Action::ThisWindowOnly).await.unwrap();assert!(!held.can_start());
        let now=vault::Status::load(&group.0).unwrap().unwrap();assert!(!now.consent.every && now.consent.generation != prior.consent.generation);
        drop(held);let _=t.await;drop(owner);
        let (client,_)=control::channel(||{});
        let (_handle,rx)=Server::launch(client,"lagging-old-consent".into(),group.0.clone(),prior.consent).unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(3)).unwrap().is_err());
    });
}
#[test]
fn a_delayed_automatic_launch_cannot_bootstrap_a_missing_profile(){
    let _guard=VAULT_FIXTURE.lock().unwrap_or_else(|p|p.into_inner());
    let group=Fixture::new();let (client,_)=control::channel(||{});
    let consent=vault::Consent{every:true,generation:0};
    let (_handle,rx)=Server::launch(client,"stale-observer".into(),group.0.clone(),consent).unwrap();
    assert!(rx.recv_timeout(Duration::from_secs(3)).unwrap().is_err());
    assert!(vault::load(&group.0).unwrap().is_none() && vault::Status::load(&group.0).unwrap().is_none());
}
#[test]
fn recovery_cannot_be_promoted_to_standing_access_without_explicit_credential_repair(){
    let _guard=VAULT_FIXTURE.lock().unwrap_or_else(|p|p.into_inner());
    let group=Fixture::new();manage_in(&group.0,Action::EveryWindow).unwrap();
    let prior=vault::Status::load(&group.0).unwrap().unwrap();prior.close(&group.0).unwrap();
    let profile=ConnectionProfile(group.0.clone());assert_eq!(profile.access().unwrap(),Some((true,false,prior.consent.generation)));
    let (client,_)=control::channel(||{});
    assert!(profile.follow(client,"auto".into(),prior.consent.generation).is_err());
    assert!(manage_in(&group.0,Action::EveryWindow).is_err());
    assert!(matches!(vault::Status::load(&group.0).unwrap().unwrap().mode,vault::Mode::Recovery));
    assert!(std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST,prior.port)).is_err());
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
        let owner = Arc::new(Owner::new(group.0.clone(), 91,47999, None).unwrap());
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
        assert!(owner.manage_with(Action::Rotate, |_,_|Err("injected failure".into())).await.is_err());
        assert!(matches!(vault::Status::load(&group.0).unwrap().unwrap().mode,vault::Mode::Recovery));
        drop(owner);
        let (client,_inbox)=control::channel(||{});
        let refused=Server::start_in(client,"next-term".into(),group.0.clone()).err().unwrap();
        assert!(refused.contains("change incomplete"));
    });
}
