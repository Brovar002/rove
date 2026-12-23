use super::protocol::Protocol;
use super::transport::{self, Lines, Timeouts};
use super::{ApprovalDecision, ClientEvent, Control, EVENT_CAPACITY, MAX_LINE};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

static FIXTURE_ID: AtomicU64 = AtomicU64::new(0);
const FAKE_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
struct Fixture {
    directory: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let directory = std::env::temp_dir().join(format!(
            "rove-codex-fixture-{}-{}",
            std::process::id(),
            FIXTURE_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&directory).unwrap();
        Self {
            directory: directory.canonicalize().unwrap(),
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

const FAKE: &str = r#"
import json,sys,time,os,signal
mode=sys.argv[1]
if mode=='signal-mask':
    blocked=signal.pthread_sigmask(signal.SIG_BLOCK,[])
    assert signal.SIGCHLD not in blocked
    assert signal.SIGTERM not in blocked
    mode='normal'
thread_id='fixture-thread'
turn=0
last_turn=None
profile=None

def send(message):
    data=json.dumps(message,ensure_ascii=False)+'\n'
    if mode=='normal' and message.get('method')=='item/agentMessage/delta':
        raw=data.encode()
        cut=len(raw)//2
        os.write(1,raw[:cut]);time.sleep(.005);os.write(1,raw[cut:])
    else:
        print(data,end='',flush=True)

def completed():
    send({'method':'turn/completed','params':{'threadId':thread_id,'turn':{'id':last_turn,'status':'completed','error':None}}})

for raw in sys.stdin:
    message=json.loads(raw)
    method=message.get('method')
    params=message.get('params',{})
    if mode=='timeout':
        continue
    if mode=='partial':
        sys.stdout.write('{"method":');sys.stdout.flush();sys.exit(0)
    if mode=='exit':
        sys.stderr.write('fixture stderr failure: synthetic-private-marker\nsynthetic-private-marker\nHTTP 401 synthetic-private-marker\n');sys.stderr.flush();sys.exit(17)
    if method=='initialize':
        assert 'jsonrpc' not in message
        assert 'item/reasoning/textDelta' in params['capabilities']['optOutNotificationMethods']
        send({'id':message['id'],'result':{'userAgent':'fixture'}})
    elif method=='initialized':
        pass
    elif method=='config/read':
        send({'id':message['id'],'result':{'config':{'mcp_servers':{},'features':{'hooks':False,'apps':False,'plugins':False}}}})
    elif method in ['thread/start','thread/resume']:
        thread_id=params.get('threadId','fixture-thread')
        if method=='thread/resume':assert params['excludeTurns'] is True
        assert params['approvalPolicy']=='on-request'
        profile=params['permissions']
        access=params['config']['permissions'][profile]
        runtime=os.path.realpath(sys.executable)
        assert access['filesystem']=={':root':'deny',':minimal':'read',os.getcwd():'write',runtime:'read'}
        assert os.path.dirname(runtime) not in access['filesystem']
        assert access['network']['enabled'] is False
        assert 'sandbox' not in params
        send({'id':message['id'],'result':{'thread':{'id':thread_id},'activePermissionProfile':{'id':profile}}})
    elif method=='turn/start':
        turn+=1;last_turn='turn-'+str(turn)
        assert params['permissions']==profile
        assert params['runtimeWorkspaceRoots']==[os.getcwd()]
        assert 'sandboxPolicy' not in params
        send({'method':'turn/started','params':{'threadId':thread_id,'turn':{'id':last_turn}}})
        if mode=='interleaved':
            completed()
            send({'id':message['id'],'result':{'turn':{'id':last_turn,'status':'inProgress'}}})
            continue
        send({'id':message['id'],'result':{'turn':{'id':last_turn,'status':'inProgress'}}})
        if mode=='interrupt':continue
        if mode=='approval':
            send({'method':'item/commandExecution/requestApproval','id':'approve-once','params':{'threadId':thread_id,'turnId':last_turn,'itemId':'cmd','command':'pwd','cwd':os.getcwd(),'additionalPermissions':{'network':{'enabled':False},'fileSystem':{'read':[os.getcwd()],'write':[os.getcwd()]}}}})
            continue
        send({'method':'item/reasoning/textDelta','params':{'threadId':thread_id,'delta':'NEVER_DISPLAY_PRIVATE'}})
        send({'method':'item/reasoning/summaryTextDelta','params':{'threadId':thread_id,'delta':'NEVER_DISPLAY_PRIVATE'}})
        send({'method':'item/completed','params':{'threadId':thread_id,'item':{'id':'reason','type':'reasoning','content':['NEVER_DISPLAY_PRIVATE'],'summary':['NEVER_DISPLAY_PRIVATE']}}})
        send({'method':'item/agentMessage/delta','params':{'threadId':thread_id,'itemId':'answer','delta':'Привет'}})
        send({'method':'item/started','params':{'threadId':thread_id,'item':{'id':'cmd','type':'commandExecution','command':'fixture command','cwd':os.getcwd(),'status':'inProgress'}}})
        send({'method':'item/commandExecution/outputDelta','params':{'threadId':thread_id,'itemId':'cmd','delta':'CHECK_FAILED\n'}})
        send({'method':'item/completed','params':{'threadId':thread_id,'item':{'id':'cmd','type':'commandExecution','command':'fixture command','status':'failed','exitCode':7,'aggregatedOutput':'CHECK_FAILED\n'}}})
        send({'method':'item/completed','params':{'threadId':thread_id,'item':{'id':'answer','type':'agentMessage','text':'Готово'}}})
        send({'method':'thread/tokenUsage/updated','params':{'threadId':thread_id,'tokenUsage':{'total':{'inputTokens':100,'cachedInputTokens':20,'outputTokens':30,'totalTokens':130}}}})
        completed()
    elif method=='turn/interrupt':
        send({'id':message['id'],'result':{}})
        send({'method':'turn/completed','params':{'threadId':thread_id,'turn':{'id':last_turn,'status':'interrupted'}}})
    elif message.get('id')=='approve-once':
        assert message['result']['decision']=='accept'
        send({'method':'item/tool/requestUserInput','id':900,'params':{'threadId':thread_id,'turnId':last_turn,'questions':[{'id':'direction','header':'Choice','question':'Choose','isSecret':False,'options':[{'label':'A','description':'First'}]}]}})
    elif message.get('id')==900:
        assert message['result']['answers']=={'direction':{'answers':['A']}}
        completed()
    else:
        raise AssertionError('unexpected request '+str(method))
"#;

fn fake(
    fixture: &Fixture,
    mode: &str,
    resume: Option<String>,
    timeout: Duration,
) -> (super::ClientHandle, async_channel::Receiver<ClientEvent>) {
    let developer_python = "/Library/Developer/CommandLineTools/usr/bin/python3";
    let python = if Path::new(developer_python).is_file() {
        developer_python
    } else {
        "/usr/bin/python3"
    };
    let mut command = Command::new(python);
    command.args(["-I", "-S", "-u", "-c", FAKE, mode]);
    command.env_clear().env("PATH", "/usr/bin:/bin");
    transport::spawn(
        command,
        fixture.directory.clone(),
        "test prompt".into(),
        resume,
        Timeouts { request: timeout },
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        false,
    )
    .unwrap()
}

fn wait_events(
    receiver: &async_channel::Receiver<ClientEvent>,
    mut done: impl FnMut(&ClientEvent) -> bool,
) -> Vec<ClientEvent> {
    let mut result = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        match receiver.try_recv() {
            Ok(event) => {
                let stop = done(&event);
                result.push(event);
                if stop {
                    return result;
                }
            }
            Err(async_channel::TryRecvError::Empty) => thread::sleep(Duration::from_millis(5)),
            Err(async_channel::TryRecvError::Closed) => {
                panic!("fixture closed unexpectedly: {result:?}")
            }
        }
        assert!(Instant::now() < deadline, "fixture timeout: {result:?}");
    }
}

#[test]
fn fake_server_streams_preserves_exit_codes_and_filters_reasoning() {
    let fixture = Fixture::new();
    let (handle, receiver) = fake(&fixture, "normal", None, FAKE_REQUEST_TIMEOUT);
    let events = wait_events(&receiver, |event| {
        matches!(event, ClientEvent::TurnCompleted { .. })
    });
    assert!(
        events
            .iter()
            .any(|event| matches!(event,ClientEvent::MessageDelta {text,..} if text=="Привет"))
    );
    assert!(events.iter().any(|event|matches!(event,ClientEvent::CommandCompleted {exit_code:Some(7),status,..} if status=="failed")));
    assert!(
        events
            .iter()
            .any(|event| matches!(event,ClientEvent::Usage(usage) if usage.total_tokens==130))
    );
    assert!(
        !serde_json::to_string(&events)
            .unwrap()
            .contains("NEVER_DISPLAY_PRIVATE")
    );
    handle.followup("second turn".into()).unwrap();
    let events = wait_events(&receiver, |event| {
        matches!(event, ClientEvent::TurnCompleted { .. })
    });
    assert!(
        events.iter().any(
            |event| matches!(event,ClientEvent::TurnCompleted {turn_id,..} if turn_id=="turn-2")
        )
    );
    handle.stop();
}

#[test]
fn resume_and_early_completed_notification_do_not_reactivate_old_turn() {
    let fixture = Fixture::new();
    let (handle, receiver) = fake(
        &fixture,
        "interleaved",
        Some("saved-thread".into()),
        FAKE_REQUEST_TIMEOUT,
    );
    let events = wait_events(&receiver, |event| {
        matches!(event, ClientEvent::TurnCompleted { .. })
    });
    assert!(events.iter().any(
        |event| matches!(event,ClientEvent::ThreadReady {thread_id} if thread_id=="saved-thread")
    ));
    thread::sleep(Duration::from_millis(20));
    handle.followup("continue".into()).unwrap();
    let events = wait_events(&receiver, |event| {
        matches!(event, ClientEvent::TurnCompleted { .. })
    });
    assert!(
        events.iter().any(
            |event| matches!(event,ClientEvent::TurnCompleted {turn_id,..} if turn_id=="turn-2")
        )
    );
    handle.stop();
}

#[test]
fn explicit_approval_and_user_answers_round_trip() {
    let fixture = Fixture::new();
    let (handle, receiver) = fake(&fixture, "approval", None, FAKE_REQUEST_TIMEOUT);
    let events = wait_events(&receiver, |event| {
        matches!(event, ClientEvent::ApprovalRequired(_))
    });
    let id = events
        .iter()
        .find_map(|event| {
            if let ClientEvent::ApprovalRequired(request) = event {
                assert!(request.paths.contains(&fixture.directory));
                Some(request.id.clone())
            } else {
                None
            }
        })
        .unwrap();
    handle.approve(id, ApprovalDecision::Accept).unwrap();
    let events = wait_events(&receiver, |event| {
        matches!(event, ClientEvent::UserInputRequired(_))
    });
    let id = events
        .iter()
        .find_map(|event| {
            if let ClientEvent::UserInputRequired(request) = event {
                Some(request.id.clone())
            } else {
                None
            }
        })
        .unwrap();
    handle
        .answer(id, BTreeMap::from([("direction".into(), vec!["A".into()])]))
        .unwrap();
    wait_events(&receiver, |event| {
        matches!(event, ClientEvent::TurnCompleted { .. })
    });
    handle.stop();
}

#[test]
fn interrupt_keeps_thread_available() {
    let fixture = Fixture::new();
    let (handle, receiver) = fake(&fixture, "interrupt", None, FAKE_REQUEST_TIMEOUT);
    wait_events(&receiver, |event| {
        matches!(event, ClientEvent::TurnStarted { .. })
    });
    handle.interrupt().unwrap();
    let events = wait_events(&receiver, |event| {
        matches!(event, ClientEvent::TurnCompleted { .. })
    });
    assert!(events.iter().any(
        |event| matches!(event,ClientEvent::TurnCompleted {status,..} if status=="interrupted")
    ));
    assert!(!handle.is_finished());
    handle.stop();
}

#[test]
fn timeout_partial_json_and_process_death_are_reported() {
    for mode in ["timeout", "partial", "exit"] {
        let fixture = Fixture::new();
        let timeout = if mode == "timeout" {
            Duration::from_millis(150)
        } else {
            FAKE_REQUEST_TIMEOUT
        };
        let (handle, receiver) = fake(&fixture, mode, None, timeout);
        let events = wait_events(&receiver, |event| matches!(event, ClientEvent::Exited(_)));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ClientEvent::Error(_))),
            "{mode}"
        );
        if mode == "exit" {
            let diagnostics: Vec<_> = events
                .iter()
                .filter_map(|event| match event {
                    ClientEvent::Diagnostic(message) => Some(message.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                diagnostics,
                [
                    crate::tr::agent_fixes::DIAGNOSTIC_OTHER.get(),
                    crate::tr::agent_fixes::DIAGNOSTIC_AUTH.get()
                ]
            );
            assert!(!format!("{events:?}").contains("synthetic-private-marker"));
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event, ClientEvent::Exited(Some(17))))
            );
        }
        handle.stop();
    }
}

fn ready_protocol(fixture: &Fixture) -> (Protocol, async_channel::Receiver<ClientEvent>) {
    let (sender, receiver) = async_channel::bounded(EVENT_CAPACITY);
    let mut protocol = Protocol::new(
        fixture.directory.clone(),
        PathBuf::from("/runtime/rove-codex"),
        "test".into(),
        None,
        sender,
        Duration::from_secs(1),
        false,
    );
    protocol.begin().unwrap();
    protocol.receive(json!({"id":1,"result":{}})).unwrap();
    protocol.receive(json!({"id":2,"result":{"config":{"mcp_servers":{},"features":{"hooks":false,"apps":false,"plugins":false}}}})).unwrap();
    let mut profile = None;
    while let Some(bytes) = protocol.outgoing() {
        let request: Value = serde_json::from_slice(&bytes).unwrap();
        if request["method"] == "thread/start" {
            profile = request.pointer("/params/permissions").cloned();
            let profile_name = profile.as_ref().and_then(Value::as_str).unwrap();
            let access = &request["params"]["config"]["permissions"][profile_name]["filesystem"];
            assert_eq!(access["/runtime/rove-codex"], "read");
            assert!(access.get("/runtime").is_none());
        }
    }
    let profile = profile.expect("thread profile");
    protocol
        .receive(json!({"id":3,"result":{"thread":{"id":"thread"},"activePermissionProfile":{"id":profile}}}))
        .unwrap();
    protocol
        .receive(json!({"id":4,"result":{"turn":{"id":"turn"}}}))
        .unwrap();
    while protocol.outgoing().is_some() {}
    while receiver.try_recv().is_ok() {}
    (protocol, receiver)
}

#[test]
fn escalation_network_symlink_and_rename_escapes_are_declined() {
    let fixture = Fixture::new();
    let outside = Fixture::new();
    std::os::unix::fs::symlink(&outside.directory, fixture.directory.join("escape")).unwrap();
    let (mut protocol, receiver) = ready_protocol(&fixture);
    for (id, method, extra) in [
        (
            1,
            "item/permissions/requestApproval",
            json!({"permissions":{"network":{"enabled":true}}}),
        ),
        (
            2,
            "item/commandExecution/requestApproval",
            json!({"command":"pwd","cwd":fixture.directory}),
        ),
        (
            3,
            "item/commandExecution/requestApproval",
            json!({"command":"pwd","cwd":fixture.directory,"networkApprovalContext":{"host":"example.com"}}),
        ),
        (
            4,
            "item/commandExecution/requestApproval",
            json!({"command":"pwd","cwd":fixture.directory,"additionalPermissions":{"fileSystem":{"write":[fixture.directory.join("escape/new")]}}}),
        ),
    ] {
        let mut params = json!({"threadId":"thread","turnId":"turn","itemId":"item"});
        params
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        protocol
            .receive(json!({"method":method,"id":id,"params":params}))
            .unwrap();
    }
    protocol.receive(json!({"method":"item/started","params":{"threadId":"thread","item":{"id":"rename","type":"fileChange","status":"inProgress","changes":[{"path":fixture.directory.join("source"),"kind":{"type":"update","movePath":outside.directory.join("target")}}]}}})).unwrap();
    protocol.receive(json!({"method":"item/fileChange/requestApproval","id":5,"params":{"threadId":"thread","turnId":"turn","itemId":"rename"}})).unwrap();
    let events: Vec<_> = std::iter::from_fn(|| receiver.try_recv().ok()).collect();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, ClientEvent::PolicyDeclined { .. }))
            .count(),
        5
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ClientEvent::ApprovalRequired(_)))
    );
    let responses: Vec<Value> = std::iter::from_fn(|| protocol.outgoing())
        .map(|bytes| serde_json::from_slice(&bytes).unwrap())
        .collect();
    assert_eq!(responses.len(), 5);
    assert!(
        responses
            .iter()
            .all(|response| response.get("result").is_some())
    );
}

#[test]
fn completed_turn_clears_pending_questions_and_late_answer_is_ignored() {
    let fixture = Fixture::new();
    let (mut protocol, receiver) = ready_protocol(&fixture);
    protocol.receive(json!({"method":"item/tool/requestUserInput","id":"question","params":{"threadId":"thread","turnId":"turn","questions":[{"id":"q","question":"choose"}]}})).unwrap();
    protocol.receive(json!({"method":"error","params":{"threadId":"thread","error":{"message":"temporary"},"willRetry":true}})).unwrap();
    protocol.receive(json!({"method":"turn/completed","params":{"threadId":"thread","turn":{"id":"turn","status":"failed","error":{"message":"final failure"}}}})).unwrap();
    protocol
        .control(Control::Answer(
            json!("question"),
            BTreeMap::from([("q".into(), vec!["answer".into()])]),
        ))
        .unwrap();
    assert!(protocol.outgoing().is_none());
    let events: Vec<_> = std::iter::from_fn(|| receiver.try_recv().ok()).collect();
    assert!(
        events
            .iter()
            .any(|event| matches!(event,ClientEvent::RequestResolved {id} if id=="question"))
    );
    assert!(events.iter().any(|event|matches!(event,ClientEvent::TurnCompleted {status,error:Some(error),..} if status=="failed"&&error=="final failure")));
}

#[test]
fn json_lines_are_incremental_and_bounded() {
    let mut lines = Lines::new(MAX_LINE);
    assert!(lines.push(b"{\"a\":").unwrap().is_empty());
    assert_eq!(lines.push(b"1}\n{\"b\":2}\n").unwrap().len(), 2);
    assert!(lines.finish().is_ok());
    let mut tiny = Lines::new(5);
    assert!(tiny.push(b"123456").is_err());
    let mut partial = Lines::new(5);
    partial.push(b"{").unwrap();
    assert!(partial.finish().is_err());
}

#[test]
fn uncorrelated_json_rpc_error_is_reported_instead_of_timing_out() {
    let fixture = Fixture::new();
    let (mut protocol, _) = ready_protocol(&fixture);
    let error = protocol
        .receive(json!({"id":null,"error":{"code":-32600,"message":"Invalid request"}}))
        .unwrap_err();
    assert!(error.contains("Invalid request"));
}

#[test]
#[ignore = "requires explicit permission to use the current Codex account; never starts a model turn"]
fn live_handshake_without_model_turn() {
    assert_eq!(
        std::env::var("ROVE_ALLOW_LIVE_HANDSHAKE").as_deref(),
        Ok("1")
    );
    let fixture = Fixture::new();
    let workdir = std::env::var_os("ROVE_LIVE_WORKDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| fixture.directory.clone())
        .canonicalize()
        .unwrap();
    std::fs::create_dir_all(workdir.join(".rove-tmp")).unwrap();
    let alias = super::resolve_executable().expect("installed Codex");
    let canonical = alias.canonicalize().unwrap();
    for (name, executable) in [("alias", &alias), ("canonical", &canonical)] {
        let mut command = Command::new(executable);
        command.args(["app-server", "--listen", "stdio://"]);
        for setting in [
            "show_raw_agent_reasoning=false",
            "shell_environment_policy.inherit=\"core\"",
            "shell_environment_policy.ignore_default_excludes=false",
            "shell_environment_policy.experimental_use_profile=false",
            "features.shell_snapshot=false",
            "allow_login_shell=false",
            "features.hooks=false",
            "features.codex_hooks=false",
            "features.apps=false",
            "features.plugins=false",
            "features.multi_agent=false",
            "features.standalone_web_search=false",
            "cloud.skills.enabled=false",
            "web_search=\"disabled\"",
            "notify=[]",
            "model_provider=\"openai\"",
        ] {
            command.args(["-c", setting]);
        }
        command.args([
            "-c",
            &format!(
                "shell_environment_policy.set.TMPDIR={}",
                serde_json::to_string(&workdir.join(".rove-tmp")).unwrap()
            ),
        ]);
        command
            .env("RUST_LOG", "warn")
            .env("PATH", super::executable_path());
        let began = Instant::now();
        let (handle, receiver) = transport::spawn(
            command,
            workdir.clone(),
            String::new(),
            None,
            Timeouts {
                request: Duration::from_secs(8),
            },
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            false,
        )
        .unwrap();
        let mut ready = false;
        let mut failure = None;
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            match receiver.try_recv() {
                Ok(ClientEvent::Diagnostic(message))
                    if message.starts_with("Rove handshake params ") =>
                {
                    std::fs::write(
                        format!("work/ai-handshake-{name}.json"),
                        message.trim_start_matches("Rove handshake params "),
                    )
                    .unwrap();
                }
                Ok(ClientEvent::Diagnostic(message)) => {
                    println!("{name} diagnostic bytes={}", message.len())
                }
                Ok(ClientEvent::ThreadReady { .. }) => {
                    ready = true;
                    break;
                }
                Ok(ClientEvent::Error(message)) => {
                    failure = Some(message);
                    break;
                }
                Ok(ClientEvent::Exited(code)) => {
                    failure = Some(format!("exited {code:?}"));
                    break;
                }
                Ok(ClientEvent::TurnStarted { .. }) => {
                    panic!("diagnostic must never start a model turn")
                }
                Ok(_) => {}
                Err(async_channel::TryRecvError::Empty) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(5))
                }
                Err(_) => {
                    failure = Some("channel ended or test deadline".into());
                    break;
                }
            }
        }
        handle.stop();
        println!(
            "{name}: ready={ready} elapsed={:?} error={failure:?}",
            began.elapsed()
        );
        if name == "canonical" {
            assert!(ready, "canonical handshake must reach ThreadReady");
        }
    }
}

#[test]
fn server_launch_path_matches_exact_canonical_runtime_grant() {
    let fixture = Fixture::new();
    let alias = fixture.directory.join("codex");
    let runtime = PathBuf::from("/bin/echo").canonicalize().unwrap();
    std::os::unix::fs::symlink(&runtime, &alias).unwrap();
    let command = super::canonical_command(&alias).unwrap();
    assert_eq!(Path::new(command.get_program()), runtime.as_path());
    assert_eq!(
        Path::new(command.get_program()).canonicalize().unwrap(),
        runtime
    );
    assert_ne!(Path::new(command.get_program()), alias.as_path());
}

#[test]
fn transport_clears_inherited_signal_mask_only_in_child() {
    thread::spawn(|| {
        struct RestoreMask(libc::sigset_t);
        impl Drop for RestoreMask {
            fn drop(&mut self) {
                // Restore only this dedicated test thread's original signal mask.
                unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut()); }
            }
        }
        let mut blocked: libc::sigset_t = unsafe { std::mem::zeroed() };
        let mut previous: libc::sigset_t = unsafe { std::mem::zeroed() };
        unsafe {
            assert_eq!(libc::sigemptyset(&mut blocked), 0);
            assert_eq!(libc::sigaddset(&mut blocked, libc::SIGCHLD), 0);
            assert_eq!(libc::sigaddset(&mut blocked, libc::SIGTERM), 0);
            assert_eq!(libc::pthread_sigmask(libc::SIG_BLOCK, &blocked, &mut previous), 0);
        }
        let _restore = RestoreMask(previous);
        let fixture = Fixture::new();
        let (handle, receiver) = fake(&fixture, "signal-mask", None, FAKE_REQUEST_TIMEOUT);
        let events = wait_events(&receiver, |event| matches!(event, ClientEvent::TurnCompleted { .. } | ClientEvent::Exited(_)));
        handle.stop();
        assert!(events.iter().any(|event| matches!(event, ClientEvent::TurnCompleted { status, .. } if status == "completed")), "child signal mask check failed");
        let mut current: libc::sigset_t = unsafe { std::mem::zeroed() };
        unsafe {
            assert_eq!(libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut current), 0);
            assert_eq!(libc::sigismember(&current, libc::SIGCHLD), 1);
            assert_eq!(libc::sigismember(&current, libc::SIGTERM), 1);
        }
    }).join().unwrap();
}

#[test]
fn stderr_diagnostics_strip_ansi_without_losing_unicode_text() {
    let styled = "\x1b[2m2026-12-11\x1b[0m \x1b[33mWARN\x1b[0m\tДоступ запрещён\n";
    assert_eq!(
        transport::plain_diagnostic(styled.as_bytes()),
        "2026-12-11 WARN\tДоступ запрещён\n"
    );
    let hyperlink = b"\x1b]8;;https://example.test/\x07visible\x1b]8;;\x07";
    assert_eq!(transport::plain_diagnostic(hyperlink), "visible");
    assert_eq!(
        transport::plain_diagnostic(b"\x1b[?25lmessage\x1b[?25h\x07"),
        "message"
    );
}

#[test]
fn reviewer_profile_cannot_change_files_or_approve_an_escalation() {
    let fixture = Fixture::new();
    let (send, _rx) = async_channel::bounded(EVENT_CAPACITY);
    let mut p = Protocol::new(
        fixture.directory.clone(),
        PathBuf::from("/runtime/rove-codex"),
        "review".into(),
        None,
        send,
        Duration::from_secs(2),
        true,
    );
    p.begin().unwrap();
    p.receive(json!({"id":1,"result":{}})).unwrap();
    p.receive(json!({"id":2,"result":{"config":{"mcp_servers":{},"features":{"hooks":false,"apps":false,"plugins":false}}}})).unwrap();
    let mut found = false;
    while let Some(bytes) = p.outgoing() {
        let msg: Value = serde_json::from_slice(&bytes).unwrap();
        if msg["method"] != "thread/start" {
            continue;
        }
        let params = &msg["params"];
        assert_eq!(params["approvalPolicy"], "never");
        let profile = &params["config"]["permissions"][params["permissions"].as_str().unwrap()];
        assert_eq!(
            profile["filesystem"][fixture.directory.to_str().unwrap()],
            "read"
        );
        assert_eq!(profile["network"]["enabled"], false);
        found = true;
    }
    assert!(found);
}
