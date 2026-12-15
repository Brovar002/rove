use super::*;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

const SESSION: &str = "01234567-89ab-cdef-0123-456789abcdef";
const FAKE: &str = r#"
import json,os,signal,sys,time
mode=sys.argv[1]
args=sys.argv[2:]
sid="01234567-89ab-cdef-0123-456789abcdef"
def flag(name):
    return args[args.index(name)+1]
assert {'-p','--restricted','--safe-mode','--strict-mcp-config','--verbose','--include-partial-messages'}.issubset(args)
assert flag('--permission-mode')=='dontAsk'
assert flag('--output-format')=='stream-json'
assert flag('--disallowedTools')=='mcp__*'
assert json.loads(flag('--settings'))['disableAllHooks']
assert flag('--allowedTools')==flag('--tools')
assert flag('--tools')==('Read,Glob,Grep' if mode=='review' else 'Read,Glob,Grep,Edit,Write')
if mode=='review':
    assert flag('--resume')==sid
else:
    assert '--resume' not in args
assert 'synthetic input' not in ' '.join(args)
if mode=='legacy':
    print('unknown option --restricted authorization: private-test',file=sys.stderr)
    sys.exit(2)
assert sys.stdin.read()=='synthetic input\n$@;!'
def event(kind,**kwargs):
    print(json.dumps(dict(type=kind,session_id=sid,**kwargs)),flush=True)
if mode=='mismatch':
    sid="01234567-89ab-cdef-0123-456789abcdee"
if mode=='hang':
    signal.signal(signal.SIGTERM,signal.SIG_IGN)
if mode=='orphan':
    signal.signal(signal.SIGTERM,signal.SIG_IGN)
    child=os.fork()
    if child==0:
        time.sleep(0.7)
        open('not-cancelled','x').close()
        os._exit(0)
event('system',subtype='init')
if mode=='orphan':
    sys.exit(0)
if mode=='hang':
    time.sleep(20)
if mode=='flood':
    for _ in range(2000):
        event('stream_event',event={'type':'content_block_delta','delta':{'type':'text_delta','text':'x'}})
if mode=='bad':
    print('{"bad":')
    sys.exit(0)
if mode=='truncated':
    sys.exit(0)
if mode=='error':
    event('result',subtype='success',is_error=True,result='simulated error')
    sys.exit(1)
if mode!='review':
    event('assistant',message={'content':[{'type':'tool_use','name':'Edit','id':'e','input':{'file_path':'sample','new_string':'private-test'}}]})
    event('user',message={'content':[{'type':'tool_result','tool_use_id':'e','content':'private-test','is_error':False}]})
event('stream_event',event={'type':'message_start'})
event('stream_event',event={'type':'content_block_delta','delta':{'type':'thinking_delta','thinking':'private-test'}})
event('stream_event',event={'type':'content_block_delta','delta':{'type':'text_delta','text':'abc'}})
event('assistant',message={'content':[{'type':'thinking','thinking':'private-test'},{'type':'text','text':'abcé'}]})
print(json.dumps(dict(type='result',session_id=sid,subtype='success',is_error=False,result='abcé',usage={'input_tokens':20,'output_tokens':10,'cache_read_input_tokens':4,'cache_creation_input_tokens':3})),end='',flush=True)
"#;

static SEQ: AtomicUsize = AtomicUsize::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "rove-claude-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn start(&self, mode: &str) -> (ClaudeHandle, async_channel::Receiver<ClientEvent>) {
        let python = "/Library/Developer/CommandLineTools/usr/bin/python3";
        let mut cmd = Command::new(if Path::new(python).is_file() {
            python
        } else {
            "/usr/bin/python3"
        });
        cmd.env_clear()
            .env("HOME", &self.0)
            .args(["-IS", "-c", FAKE, mode]);
        run(
            cmd,
            self.0.clone(),
            "synthetic input\n$@;!".into(),
            matches!(mode, "review" | "mismatch").then(|| SESSION.into()),
            Arc::default(),
            mode == "review",
        )
        .unwrap()
    }
    fn events(&self, mode: &str) -> Vec<ClientEvent> {
        let (handle, rx) = self.start(mode);
        let mut events = vec![];
        while let Ok(event) = rx.recv_blocking() {
            events.push(event)
        }
        handle.stop();
        events
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

#[test]
fn edit_stream_reports_tool_usage_session_and_only_visible_text() {
    let events = Fixture::new().events("edit");
    assert!(!format!("{events:?}").contains("private-test"));
    assert!(
        matches!(events.first(),Some(ClientEvent::ThreadReady{thread_id}) if thread_id==SESSION)
    );
    assert!(events.iter().any(
        |e| matches!(e,ClientEvent::FileChanged{paths,..} if paths==&[PathBuf::from("sample")])
    ));
    assert!(
        events
            .iter()
            .any(|e| matches!(e,ClientEvent::CommandStarted{command,..} if command=="Edit sample"))
    );
    let mut ids = events.iter().filter_map(|e| {
        if let ClientEvent::MessageCompleted { item_id, text } = e {
            Some((item_id, text))
        } else {
            None
        }
    });
    let (id, final_text) = ids.next().unwrap();
    assert_eq!(final_text, "abcé");
    assert!(ids.next().is_none());
    assert!(events.iter().any(
        |e| matches!(e,ClientEvent::MessageDelta{item_id,text} if item_id==id && text=="abc")
    ));
    assert!(events.iter().any(
        |e| matches!(e,ClientEvent::Usage(u) if u.total_tokens==37 && u.cached_input_tokens==4)
    ));
    assert!(
        events
            .iter()
            .any(|e| matches!(e,ClientEvent::TurnCompleted{status,..} if status=="completed"))
    );
}

#[test]
fn review_resumes_only_explicit_uuid_and_never_grants_write_tools() {
    let f = Fixture::new();
    let events = f.events("review");
    assert!(
        events
            .iter()
            .any(|e| matches!(e,ClientEvent::TurnCompleted{status,..} if status=="completed"))
    );
    for id in [
        "",
        "last",
        "/tmp/history.json",
        "--continue",
        "01234567-89ab-cdef-0123-456789abcdef ",
    ] {
        assert!(!is_session_id(id));
    }
}

#[test]
fn malformed_output_legacy_versions_and_wrong_sessions_fail_closed() {
    let f = Fixture::new();
    for mode in ["bad", "truncated", "legacy", "error", "mismatch"] {
        let events = f.events(mode);
        assert!(
            events.iter().any(|e| matches!(e, ClientEvent::Error(_))),
            "{mode}: {events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, ClientEvent::TurnCompleted { .. }))
        );
        assert!(!format!("{events:?}").contains("private-test"));
        if mode == "legacy" {
            assert!(format!("{events:?}").contains("--restricted"));
        }
    }
}

#[test]
fn cancellation_stops_a_stalled_or_backpressured_worker() {
    let f = Fixture::new();
    for mode in ["hang", "flood"] {
        let (handle, rx) = f.start(mode);
        assert!(matches!(
            rx.recv_blocking().unwrap(),
            ClientEvent::ThreadReady { .. }
        ));
        if mode == "flood" {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline && !rx.is_full() {
                std::thread::sleep(Duration::from_millis(5))
            }
            assert!(rx.is_full())
        }
        let start = Instant::now();
        handle.interrupt().unwrap();
        handle.stop();
        handle.stop();
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}

#[test]
fn fragmented_utf8_and_oversized_lines() {
    let (sender, rx) = async_channel::bounded(4);
    let output = transport::Out {
        sender,
        cancel: Arc::default(),
    };
    let mut s = protocol::Stream::new("/test".into(), None);
    for b in "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Мир\"}]}}\n".as_bytes(){
        s.feed(std::slice::from_ref(b),&output).unwrap();
    }
    assert!(matches!(rx.try_recv().unwrap(),ClientEvent::MessageCompleted{text,..} if text=="Мир"));
    assert!(s.feed(&vec![b'a'; 8 * 1024 * 1024 + 1], &output).is_err());
}

#[test]
fn cancelling_reaps_descendants_even_if_the_group_leader_already_exited() {
    let f = Fixture::new();
    let (handle, rx) = f.start("orphan");
    assert!(matches!(
        rx.recv_blocking().unwrap(),
        ClientEvent::ThreadReady { .. }
    ));
    // The child holds the same stdout pipe after its parent exits.
    std::thread::sleep(Duration::from_millis(100));
    handle.stop();
    std::thread::sleep(Duration::from_millis(750));
    assert!(!f.0.join("not-cancelled").exists());
}
