//! Own each character's Engine and QuickJS runtime on one thread. The bridge
//! thread owns the view, shared config and agent endpoints. A network batch
//! must be consumed before its successor is scheduled.
use super::*;
use std::sync::mpsc;
use tokio::sync::oneshot;
pub(super) struct Batch {
    pub generation: u64,
    pub outputs: Vec<Output>,
    pub consumed: oneshot::Sender<()>,
}
type Job = Box<dyn FnOnce(&mut Engine) + Send>;
enum Command {
    Call(Job),
    Network { generation: u64, events: Vec<Delivery>, reply: oneshot::Sender<Vec<Output>> },
    Connect { generation: u64, reply: mpsc::Sender<(familiar_net::Events, Vec<Output>)> },
}
pub(super) struct Worker {
    tx: mpsc::SyncSender<Command>,
    deadline: Arc<Mutex<Option<Instant>>>,
    reader: Option<tokio::task::JoinHandle<()>>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(task) = self.reader.take() {
            task.abort()
        }
    }
}
impl Worker {
    pub fn new(
        config: Config,
        world: World,
        character: Option<familiar_config::Character>,
        agents: bool,
    ) -> Result<(Self, Vec<Output>), String> {
        let (tx, rx) = mpsc::sync_channel(8);
        let (init, ready) = mpsc::channel();
        let deadline = Arc::new(Mutex::new(None));
        let next = deadline.clone();
        std::thread::Builder::new()
            .name("familiar-session".into())
            .spawn(move || {
                let _guard = runtime().enter();
                let (mut engine, mut out) = Engine::new(&config, world, character);
                if let Err(e) = engine.enable_workspace() {
                    out.push(Output::Notice(format!("Draft recovery unavailable: {e}")));
                }
                engine.set_webviews_supported(true);
                engine.set_agents_supported(agents);
                if init.send(out).is_err() {
                    return;
                }
                let mut current = 0;
                while let Ok(command) = rx.recv() {
                    match command {
                        Command::Call(job) => job(&mut engine),
                        Command::Connect { generation, reply } => {
                            current = generation;
                            let _ = reply.send(engine.connect());
                        }
                        Command::Network { generation, events, reply } => {
                            if generation != current {
                                continue;
                            }
                            let mut out = Vec::new();
                            for event in events {
                                out.extend(engine.handle_event(event.event));
                            }
                            *next.lock().unwrap() = engine.next_deadline();
                            let _ = reply.send(out);
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok((Self { tx, deadline, reader: None }, ready.recv().map_err(|e| e.to_string())?))
    }
    pub fn call<T: Send + 'static>(&self, job: impl FnOnce(&mut Engine) -> T + Send + 'static) -> T {
        let (reply, answer) = mpsc::channel();
        let next = self.deadline.clone();
        self.tx
            .send(Command::Call(Box::new(move |engine| {
                let result = job(engine);
                *next.lock().unwrap() = engine.next_deadline();
                let _ = reply.send(result);
            })))
            .expect("session worker closed");
        answer.recv().expect("session worker stopped")
    }
    pub fn next_deadline(&self) -> Option<Instant> {
        *self.deadline.lock().unwrap()
    }
    pub fn reload(&self, config: &Config) -> Vec<Output> {
        let config = config.clone();
        self.call(move |e| e.reload(&config))
    }
    pub fn connect(&mut self, id: u64, generation: u64, inbox: &Arc<Inbox>) -> Vec<Output> {
        if let Some(old) = self.reader.take() {
            old.abort()
        }
        let (reply, answer) = mpsc::channel();
        self.tx.send(Command::Connect { generation, reply }).unwrap();
        let (mut events, out) = answer.recv().unwrap();
        let tx = self.tx.clone();
        let weak = Arc::downgrade(inbox);
        self.reader = Some(runtime().spawn(async move {
            while let Some(first) = events.delivery().await {
                let mut batch = vec![first];
                while batch.len() < BATCH_LIMIT {
                    let Ok(d) = events.try_delivery() else { break };
                    batch.push(d);
                }
                let (reply, answer) = oneshot::channel();
                // The only other producer is the main thread with one outstanding synchronous request.
                if tx.try_send(Command::Network { generation, events: batch, reply }).is_err() {
                    break;
                }
                let Ok(outputs) = answer.await else { break };
                let Some(inbox) = weak.upgrade() else { break };
                let (consumed, ack) = oneshot::channel();
                inbox.events.lock().unwrap().push_back(Batch { generation, outputs, consumed });
                inbox.wake(id);
                drop(inbox);
                if ack.await.is_err() {
                    break;
                }
            }
        }));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn slow_script_does_not_block_another_world() {
        let socket = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let world = World { host: "127.0.0.1".into(), port: socket.local_addr().unwrap().port(), ..Default::default() };
        let (mut busy, _) = Worker::new(Config::default(), world, None, false).unwrap();
        let (other, _) = Worker::new(Config::default(), World::default(), None, false).unwrap();
        busy.call(|e| {
            e.set_script_host(Box::new(familiar_script::JsHost::new().unwrap()));
            e.submit("/@mu.on('line', t => { let n = 0; for (let i=0; i<250; i++) n += i; return n > 0; })", false);
        });
        let inbox =
            Arc::new(Inbox { events: Mutex::default(), woken: AtomicBool::new(false), agent: Mutex::default() });
        let lines = if std::env::var_os("FAMILIAR_STRESS").is_some() { 50_000 } else { 1_000 };
        let writer = std::thread::spawn(move || {
            let (mut conn, _) = socket.accept().unwrap();
            let line = format!("{}\r\n", "a".repeat(1024));
            for _ in 0..lines {
                conn.write_all(line.as_bytes()).unwrap();
            }
            conn.shutdown(std::net::Shutdown::Write).unwrap();
        });
        busy.connect(1, 1, &inbox);
        let start = Instant::now();
        let mut timings = Vec::new();
        let mut received = 0;
        while received < lines {
            assert!(start.elapsed() < Duration::from_secs(90));
            let t = Instant::now();
            let reply = other.call(|e| e.submit("/echo interactive", false));
            timings.push(t.elapsed());
            assert!(!reply.is_empty());
            let batch = inbox.events.lock().unwrap().pop_front();
            if let Some(batch) = batch {
                assert_eq!(batch.generation, 1);
                received +=
                    batch.outputs.iter().filter(|o| matches!(o, Output::Line { target: Target::Main, .. })).count();
                batch.consumed.send(()).unwrap();
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        writer.join().unwrap();
        assert_eq!(received, lines);
        timings.sort();
        eprintln!(
            "{lines} lines in {:?}, second session p95 {:?}, max {:?}",
            start.elapsed(),
            timings[timings.len() * 95 / 100],
            timings.last().unwrap()
        );
    }
}
