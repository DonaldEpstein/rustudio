//! How long the engine keeps what scripts hand it: a thread's task library
//! state ends with the thread.

use super::*;

fn edit_runtime() -> Runtime {
    let rt = Runtime::new().unwrap();
    rt.enter(World::new(Document::new_place(), RunMode::Edit));
    rt.bind_globals().unwrap();
    rt
}

fn exec(rt: &Runtime, src: &str) {
    rt.lua.load(src).set_name("=test").exec().unwrap();
    rt.dispatch();
}

fn frames(rt: &Runtime, n: usize) {
    for _ in 0..n {
        rt.edit_frame(1.0 / 60.0, true);
    }
}

fn errors(rt: &Runtime) -> Vec<String> {
    let mut w = world(&rt.lua).unwrap();
    std::mem::take(&mut w.output).into_iter().filter(|(l, _)| *l == Level::Error).map(|(_, s)| s).collect()
}

/// Makes 300 delayed threads with `make` (their function yields once), lets
/// the delays come due and the threads be collected, then has as many new
/// threads take each task call.
fn new_threads_after(make: &str) {
    let rt = edit_runtime();
    exec(&rt, &format!("for i = 1, 300 do {make} end"));
    frames(&rt, 3);
    errors(&rt);
    rt.gc_collect();
    rt.gc_collect();
    exec(
        &rt,
        r#"
        _G.ran = 0
        local function run() _G.ran += 1 end
        for i = 1, 300 do
            task.defer(run)
            task.defer(run, i)
            task.delay(0, run)
            task.delay(0, run, i)
            task.spawn(run)
            task.spawn(coroutine.create(run))
            task.spawn(function() task.wait() run() end)
        end
        "#,
    );
    frames(&rt, 3);
    let failed = errors(&rt);
    assert!(failed.is_empty(), "{make}: {:?}", failed.first());
    assert_eq!(rt.lua.load("return _G.ran").eval::<usize>().unwrap(), 300 * 7, "{make}");
}

#[test]
fn a_new_thread_has_no_task_state_of_a_collected_one() {
    // Closed, returned, raised and cancelled while their delays wait.
    new_threads_after("coroutine.close(task.delay(0, function() end))");
    new_threads_after("local t = coroutine.create(function() end) task.delay(0, t) coroutine.resume(t)");
    new_threads_after("local t = coroutine.create(function() error('x') end) task.delay(0, t) coroutine.resume(t)");
    new_threads_after("task.cancel(task.delay(0, function() end))");
    // Run to the end by the delay itself.
    new_threads_after("task.delay(0, function() end)");
}

#[test]
fn a_delay_due_on_a_dead_thread_leaves_that_thread_delayed() {
    let rt = edit_runtime();
    exec(
        &rt,
        r#"
        _G.pending = task.delay(60, function() end)
        _G.dead = task.delay(0, function() end)
        coroutine.close(_G.dead)
        "#,
    );
    frames(&rt, 3);
    rt.gc_collect();
    exec(
        &rt,
        r#"
        for _, t in {_G.pending, _G.dead} do
            for _, name in {"defer", "spawn"} do
                local ok, err = pcall(task[name], t)
                assert(not ok and string.find(err, "Cannot call task." .. name .. " on a thread that is already 'delayed' in the task library", 1, true), tostring(err))
            end
        end
        -- A thread the dead one's holder makes is its own.
        task.defer(coroutine.create(function() end))
        task.cancel(_G.dead)
        task.defer(_G.dead)
        "#,
    );
}
