//! A permit travels with each event through frontend relays. A stalled UI
//! eventually stops reads instead of moving the backlog into another queue.
use crate::SessionEvent;
use std::sync::{Arc, Mutex};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

const BYTES: usize = 4 * 1024 * 1024;
const EVENTS: usize = 2048;
#[derive(Debug)]
pub struct Delivery {
    pub event: SessionEvent,
    _bytes: OwnedSemaphorePermit,
    _slot: OwnedSemaphorePermit,
}
pub struct Events(mpsc::Receiver<Delivery>);
impl Events {
    pub fn try_delivery(&mut self) -> Result<Delivery, mpsc::error::TryRecvError> {
        self.0.try_recv()
    }
    pub async fn delivery(&mut self) -> Option<Delivery> {
        self.0.recv().await
    }
    pub async fn recv(&mut self) -> Option<SessionEvent> {
        self.delivery().await.map(|d| d.event)
    }
    pub fn try_recv(&mut self) -> Result<SessionEvent, mpsc::error::TryRecvError> {
        self.0.try_recv().map(|d| d.event)
    }
}
pub(crate) struct Producer {
    tx: mpsc::Sender<Delivery>,
    pending: Mutex<Vec<SessionEvent>>,
    bytes: Arc<Semaphore>,
    slots: Arc<Semaphore>,
}
pub(crate) fn channel() -> (Producer, Events) {
    let (tx, rx) = mpsc::channel(EVENTS);
    (
        Producer {
            tx,
            pending: Mutex::default(),
            bytes: Arc::new(Semaphore::new(BYTES)),
            slots: Arc::new(Semaphore::new(EVENTS)),
        },
        Events(rx),
    )
}
impl Producer {
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
    // Only called by the synchronous parser within a single input batch.
    pub fn send(&self, event: SessionEvent) -> Result<(), ()> {
        if self.is_closed() {
            return Err(());
        }
        self.pending.lock().unwrap().push(event);
        Ok(())
    }
    pub async fn publish(&self) -> bool {
        let events = std::mem::take(&mut *self.pending.lock().unwrap());
        for event in events {
            use SessionEvent::*;
            let size = std::mem::size_of::<Delivery>()
                + match &event {
                    Line(t) | Prompt(t) | PartialLine(t) | Notice(t) | Disconnected { error: Some(t) } => t.capacity(),
                    Gmcp { package, data } => package.capacity() + data.capacity(),
                    Subnegotiation { data, .. } => data.capacity(),
                    Mssp(vars) => vars
                        .iter()
                        .map(|(k, v)| {
                            k.capacity()
                                + v.capacity() * std::mem::size_of::<String>()
                                + v.iter().map(String::capacity).sum::<usize>()
                        })
                        .sum(),
                    _ => 0,
                };
            let _bytes = self.bytes.clone().acquire_many_owned(size.min(BYTES) as u32).await.unwrap();
            let _slot = self.slots.clone().acquire_owned().await.unwrap();
            if self.tx.send(Delivery { event, _bytes, _slot }).await.is_err() {
                return false;
            }
        }
        true
    }
}
#[tokio::test]
async fn slow_relay_holds_budget_until_consumed() {
    let (tx, mut rx) = channel();
    tx.send(SessionEvent::Line("x".repeat(BYTES))).unwrap();
    tx.send(SessionEvent::Line("end".into())).unwrap();
    let producer = tokio::spawn(async move { tx.publish().await });
    let first = rx.delivery().await.unwrap();
    assert!(rx.try_recv().is_err());
    drop(first);
    assert_eq!(rx.recv().await, Some(SessionEvent::Line("end".into())));
    assert!(producer.await.unwrap());
}
