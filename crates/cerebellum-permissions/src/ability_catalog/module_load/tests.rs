use std::{
    future::Future,
    sync::mpsc,
    task::{Context, Waker},
    time::Duration,
};

use tokio::{runtime::Builder, sync::oneshot, time::advance};

use super::*;

#[tokio::test(start_paused = true)]
async fn compile_slot_stays_taken_after_the_waiter_times_out() {
    static SLOTS: Semaphore = Semaphore::const_new(1);
    let (started, running) = oneshot::channel();
    let (release, hold) = mpsc::channel();
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut first = Box::pin(compile(&SLOTS, deadline, move || {
        started.send(()).unwrap();
        let _ = hold.recv();
        Ok(())
    }));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(first.as_mut().poll(&mut cx).is_pending());
    running.await.unwrap();

    advance(Duration::from_secs(1)).await;
    assert!(matches!(
        first.await,
        Err(VerifyError::Rpc(ReadError::Deadline, _))
    ));
    assert!(
        SLOTS.try_acquire().is_err(),
        "the worker still owns the only compile slot"
    );
    release.send(()).unwrap();
    let second = compile(&SLOTS, Instant::now() + Duration::from_secs(1), || Ok(()));
    assert!(second.await.is_ok());
}

#[test]
fn compile_skips_work_if_deadline_passes_in_blocking_queue() {
    static SLOTS: Semaphore = Semaphore::const_new(1);
    Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(async {
            let (release, hold) = mpsc::channel();
            let blocker = spawn_blocking(move || hold.recv().unwrap());
            let (ran, did_run) = oneshot::channel();
            let deadline = Instant::now() + Duration::from_secs(1);
            let mut work = Box::pin(compile(&SLOTS, deadline, move || {
                ran.send(()).unwrap();
                Ok(())
            }));
            assert!(work
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending());

            advance(Duration::from_secs(1)).await;
            release.send(()).unwrap();
            blocker.await.unwrap();
            // With one blocking thread, the barrier runs after the queued compile closure.
            spawn_blocking(|| ()).await.unwrap();
            assert!(did_run.await.is_err(), "the expired load ran");
            assert!(matches!(
                work.await,
                Err(VerifyError::Rpc(ReadError::Deadline, _))
            ));
        });
}
