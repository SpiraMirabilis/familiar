use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use familiar_engine::script::{ScriptAction, ScriptContext, ScriptHost};

use super::{JsHost, TIME_LIMIT};

fn host() -> JsHost {
    JsHost::new().expect("QuickJS starts")
}

fn errors(actions: &[ScriptAction]) -> Vec<&str> {
    actions
        .iter()
        .filter_map(|a| match a {
            ScriptAction::Error(e) => Some(e.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn eval_results_and_errors() {
    let mut js = host();
    assert_eq!(js.eval("1 + 2").unwrap().as_deref(), Some("3"));
    assert_eq!(js.eval("({a: [1, 'x']})").unwrap().as_deref(), Some(r#"{"a":[1,"x"]}"#));
    assert_eq!(js.eval("'text'").unwrap().as_deref(), Some("text"));
    assert_eq!(js.eval("var x = 5").unwrap(), None);
    // Definitions persist between evals, like BeipMU's /@function.
    js.eval("function double(n) { return n * 2 }").unwrap();
    assert_eq!(js.eval("double(x)").unwrap().as_deref(), Some("10"));
    let err = js.eval("undefinedThing()").unwrap_err();
    assert!(err.contains("undefinedThing"), "{err}");
    let syntax = js.eval("function (").unwrap_err();
    assert!(syntax.starts_with("SyntaxError: "), "{syntax}");
    assert!(err.starts_with("ReferenceError: "), "{err}");
}

#[test]
fn api_calls_become_actions() {
    let mut js = host();
    js.eval(r#"mu.send("look"); mu.input("k orc"); mu.echo("hi", 1, {a: 1}); mu.notice("note"); mu.spawn("Chat", "msg"); mu.gmcp("Char.Skills.Get", {group: "x"}); mu.gmcp("Core.Ping"); console.log("logged")"#)
        .unwrap();
    assert_eq!(
        js.take_actions(),
        vec![
            ScriptAction::Send("look".into()),
            ScriptAction::Input("k orc".into()),
            ScriptAction::Display(r#"hi 1 {"a":1}"#.into()),
            ScriptAction::Notice("note".into()),
            ScriptAction::Spawn { window: "Chat".into(), text: "msg".into() },
            ScriptAction::Gmcp { package: "Char.Skills.Get".into(), data: Some(r#"{"group":"x"}"#.into()) },
            ScriptAction::Gmcp { package: "Core.Ping".into(), data: None },
            ScriptAction::Notice("logged".into()),
        ]
    );
    assert!(js.take_actions().is_empty());
}

#[test]
fn line_and_send_hooks() {
    let mut js = host();
    js.eval(
        r#"
        mu.on("line", text => !text.startsWith("[spam]"));
        mu.on("send", cmd => cmd === "secret" ? false : cmd === "n" ? "north" : undefined);
        mu.on("receive", text => { if (text.includes("bell")) mu.notice("ding") });
    "#,
    )
    .unwrap();
    assert!(!js.on_line("hello").gag);
    assert!(js.on_line("[spam] buy now").gag);
    assert_eq!(js.on_send("n").as_deref(), Some("north"));
    assert_eq!(js.on_send("look").as_deref(), Some("look"));
    assert_eq!(js.on_send("secret"), None);
    js.on_receive("the bell rings");
    assert_eq!(js.take_actions(), vec![ScriptAction::Notice("ding".into())]);
}

#[test]
fn handler_errors_are_reported_and_others_still_run() {
    let mut js = host();
    js.eval(r#"mu.on("LINE", t => { throw new Error("boom") }); mu.on("line", t => false);"#).unwrap();
    assert!(js.on_line("x").gag, "the second handler still ran");
    let actions = js.take_actions();
    let errs = errors(&actions);
    assert_eq!(errs.len(), 1);
    assert!(errs[0].contains("boom"), "{errs:?}");
    // A broken send hook passes the command through rather than eating it.
    js.eval(r#"mu.on("send", c => { throw "nope" })"#).unwrap();
    assert_eq!(js.on_send("look").as_deref(), Some("look"));
}

#[test]
fn timers() {
    let mut js = host();
    assert_eq!(js.next_deadline(), None);
    js.eval(
        r#"
        let ticks = 0;
        setTimeout(() => mu.notice("once"), 50);
        const id = setInterval(() => { ticks++; if (ticks === 3) clearInterval(id) }, 20);
    "#,
    )
    .unwrap();
    let first = js.next_deadline().expect("a timer is pending");
    assert!(first > Instant::now() + Duration::from_millis(5));
    // Run the clock forward by simulated time.
    let start = Instant::now();
    for step in 1..=20 {
        js.tick(start + Duration::from_millis(step * 10));
    }
    assert_eq!(js.take_actions(), vec![ScriptAction::Notice("once".into())]);
    assert_eq!(js.eval("ticks").unwrap().as_deref(), Some("3"));
    assert_eq!(js.next_deadline(), None);
}

#[test]
fn variables_and_context() {
    let mut js = host();
    js.set_variables(&BTreeMap::from([("target".to_string(), "orc".to_string())]));
    js.set_context(&ScriptContext { world: "Aardwolf".into(), character: Some("Bob".into()), connected: true, ..Default::default() });
    assert_eq!(js.eval("mu.vars.target + ' ' + mu.world + ' ' + mu.character + ' ' + mu.connected").unwrap().as_deref(), Some("orc Aardwolf Bob true"));
    js.eval("mu.vars.hp = 50; delete mu.vars.target").unwrap();
    assert_eq!(
        js.take_actions(),
        vec![
            ScriptAction::SetVariable { name: "hp".into(), value: Some("50".into()) },
            ScriptAction::SetVariable { name: "target".into(), value: None },
        ]
    );
    assert_eq!(js.eval("Object.keys(mu.vars)").unwrap().as_deref(), Some(r#"["hp"]"#));
}

#[test]
fn gmcp_events_and_trigger_calls() {
    let mut js = host();
    js.eval(
        r#"
        mu.on("gmcp:Char.Vitals", v => mu.notice("hp " + v.hp));
        mu.on("gmcp", (pkg, data) => mu.notice("any " + pkg));
        function onAttack(line, who) { mu.send("kill " + who) }
    "#,
    )
    .unwrap();
    js.on_gmcp("char.vitals", r#"{"hp": 7}"#);
    js.call("onAttack", &["The orc attacks you".into(), "orc".into()]);
    js.call("missing", &[]);
    let actions = js.take_actions();
    assert_eq!(actions[0], ScriptAction::Notice("any char.vitals".into()));
    assert_eq!(actions[1], ScriptAction::Notice("hp 7".into()));
    assert_eq!(actions[2], ScriptAction::Send("kill orc".into()));
    assert!(errors(&actions)[0].contains("isn't a function"));
}

#[test]
fn promises_run() {
    let mut js = host();
    js.eval("(async () => { await null; mu.notice('after await') })()").unwrap();
    assert_eq!(js.take_actions(), vec![ScriptAction::Notice("after await".into())]);
    js.eval("Promise.reject(new Error('rejected'))").unwrap();
}

#[test]
fn runaway_scripts_are_stopped() {
    let mut js = host();
    let started = Instant::now();
    let err = js.eval("while (true) {}").unwrap_err();
    assert!(err.contains("was stopped"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(5));
    // The runtime still works afterwards.
    assert_eq!(js.eval("2 * 21").unwrap().as_deref(), Some("42"));
}

#[test]
fn hooks_that_keep_overrunning_are_turned_off() {
    let mut js = host();
    js.eval("mu.on('line', () => { for (;;) {} })").unwrap();
    assert!(!js.on_line("one").gag);
    assert!(!js.on_line("two").gag);
    let actions = js.take_actions();
    assert!(errors(&actions).iter().any(|e| e.contains("/script reload")), "{actions:?}");
    // No longer called, so this returns at once.
    let began = Instant::now();
    assert!(!js.on_line("three").gag);
    assert!(began.elapsed() < TIME_LIMIT);
    assert!(js.take_actions().is_empty());
}

#[test]
fn script_files() {
    let dir = std::env::temp_dir().join(format!("mu-script-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let good = dir.join("good.js");
    std::fs::write(&good, "function hello() { return 'hi' }").unwrap();
    let bad = dir.join("bad.js");
    std::fs::write(&bad, "\n\nnot valid js (").unwrap();
    let mut js = host();
    js.load_file(&good).unwrap();
    assert_eq!(js.eval("hello()").unwrap().as_deref(), Some("hi"));
    let err = js.load_file(&bad).unwrap_err();
    assert!(err.contains("bad.js"), "the file name is in the error: {err}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn beipmu_hooks_and_objects() {
    let mut js = host();
    // From BeipMU's scripting examples: OnReceive returns true when it has handled the line.
    js.eval(
        r#"
        var count = 0;
        function Toggle(string, window) {
            if (string.search("trigger") > -1) count++;
            if (count == 2) { window.connection.display("<Triggered>" + string); count = 0; return true; }
            return false;
        }
        window.connection.SetOnReceive(Toggle, window);
        function Who(string, window) { if (string == "@@practice") { window.output.write("handled"); return true; } return false; }
        window.Connection.setOnSend(Who, window);
        "#,
    )
    .unwrap();
    assert!(!js.on_line("a trigger here").gag);
    assert!(js.on_line("trigger again").gag, "handled lines are hidden");
    assert_eq!(js.on_send("@@practice"), None, "handled commands aren't sent");
    assert_eq!(js.on_send("look").as_deref(), Some("look"));
    assert_eq!(js.take_actions(), [ScriptAction::Display("<Triggered>trigger again".into()), ScriptAction::Display("handled".into())]);

    js.eval(r#"window.run("buy torch"); window.SetVariable("hp", 5); window.input.Set("say "); app.PlaySound("/tmp/x.wav"); window.connection.Receive("fake line")"#)
        .unwrap();
    assert_eq!(
        js.take_actions(),
        [
            ScriptAction::Input("buy torch".into()),
            ScriptAction::SetVariable { name: "hp".into(), value: Some("5".into()) },
            ScriptAction::SetInput("say ".into()),
            ScriptAction::PlaySound("/tmp/x.wav".into()),
            ScriptAction::Receive("fake line".into()),
        ]
    );
    let err = js.eval("app.ActiveXObject('WScript.Shell')").unwrap_err();
    assert!(err.contains("isn't available"), "{err}");
}

#[test]
fn beipmu_text_windows_timers_and_trigger_scripts() {
    let mut js = host();
    js.eval(
        r#"
        var wndText = app.NewWindow_Text();
        window.MakeDocking(wndText.properties.hwnd).Dock(2);
        function ShowText(ranges, line, window) {
            wndText.Add(line.String.substring(ranges.Item(2), ranges.Item(3)) + " " + ranges.Count + " " + window.Title);
        }
        var fired = 0;
        var t = app.CreateInterval(100, function (data) { fired += data; return fired >= 2; }, 1);
        "#,
    )
    .unwrap();
    js.set_context(&ScriptContext { world: "W".into(), character: Some("Bob".into()), ..ScriptContext::default() });
    // Engine-style arguments for a "beipmu:" trigger: the line, then start/end pairs.
    js.call("beipmu:ShowText", &["Bob pages: hi".into(), "0".into(), "13".into(), "0".into(), "3".into()]);
    assert_eq!(js.take_actions(), [ScriptAction::Spawn { window: "Script 1".into(), text: "Bob 4 Bob @ W".into() }]);

    let start = Instant::now();
    for step in 1..=4 {
        js.tick(start + Duration::from_millis(150 * step));
    }
    assert_eq!(js.eval("fired + ' ' + t.Active").unwrap().as_deref(), Some("2 false"), "returning true stops the timer");
    assert!(errors(&js.take_actions()).is_empty());
}

#[test]
fn hardening_timers_vars_listeners_and_beipmu() {
    let mut js = host();
    // Infinite / NaN delays don't panic.
    js.eval("setTimeout(() => mu.notice('inf'), Infinity); setTimeout(() => mu.notice('nan'), NaN);").unwrap();
    js.tick(Instant::now() + Duration::from_secs(10));

    // mu.off() during dispatch doesn't skip the next listener.
    js.eval(
        r#"
        let seen = [];
        function first() { seen.push(1); mu.off("line", first); }
        function second() { seen.push(2); }
        mu.on("line", first);
        mu.on("line", second);
        "#,
    )
    .unwrap();
    js.on_line("test");
    assert_eq!(js.eval("seen.join(',')").unwrap().as_deref(), Some("1,2"));

    // mu.vars has a null prototype so Object.prototype keys aren't reported as variables.
    assert_eq!(js.eval("('toString' in mu.vars) + ' ' + (mu.vars.toString === undefined)").unwrap().as_deref(), Some("false true"));

    // RunFile rejects newline injection.
    assert!(js.eval(r#"window.RunFile("ok.txt\n/eval 1")"#).is_err());

    // timer.Active = false stops the timer.
    js.eval("var n = 0; var t = app.CreateInterval(10, () => { n++; }); t.Active = false;").unwrap();
    js.tick(Instant::now() + Duration::from_secs(1));
    assert_eq!(js.eval("n").unwrap().as_deref(), Some("0"));

    // Infinite promise chain is capped instead of hanging.
    let _ = js.take_actions();
    js.eval("function spin() { Promise.resolve().then(spin); } spin();").unwrap();
    let actions = js.take_actions();
    assert!(errors(&actions).iter().any(|e| e.contains("promise jobs exceeded")), "{actions:?}");
}

#[test]
fn mssp_and_subnegotiation_events_reach_scripts() {
    let mut js = JsHost::new().unwrap();
    js.eval(
        r#"
        var gotMssp = null;
        var gotSub = null;
        mu.on("mssp", (vars) => { gotMssp = vars; });
        mu.on("subnegotiation", (opt, bytes) => { gotSub = [opt, bytes]; });
        "#,
    )
    .unwrap();
    js.on_mssp(&[("NAME".into(), vec!["TestMUD".into()]), ("PORT".into(), vec!["4000".into(), "4443".into()])]);
    js.on_subnegotiation(69, &[1, 2, 3]);
    assert_eq!(js.eval("gotMssp.NAME + ':' + gotMssp.PORT.join('/')").unwrap().as_deref(), Some("TestMUD:4000/4443"));
    assert_eq!(js.eval("gotSub[0] + ':' + gotSub[1].join(',')").unwrap().as_deref(), Some("69:1,2,3"));
}

#[test]
fn runtime_triggers_aliases_timers_store_gmcp_cache_and_line_restyle() {
    let mut js = host();
    js.set_store(r#"{"visits":3}"#);
    js.set_context(&ScriptContext {
        world: "Vale".into(),
        connected: true,
        mcp_active: true,
        room: Some(familiar_engine::script::ScriptRoom {
            id: 7,
            name: "Town Square".into(),
            area: "Vale".into(),
            exits: vec!["n".into(), "s".into()],
            ..Default::default()
        }),
        ..Default::default()
    });
    js.eval(
        r##"
        // Runtime trigger with restyle & one-shot
        const t = mu.trigger(/^Alert: (.+)/, (m) => ({ text: "[!] " + m[1], fg: "#ff0000", bold: true }), { once: true });
        // Runtime alias
        mu.alias("gg", "say good game $*");
        // Named timer replacement
        let timerRuns = 0;
        mu.setTimer("buff", 50, () => { timerRuns += 10; });
        mu.setTimer("buff", 20, () => { timerRuns += 1; });
        // mu.once & mu.offAll
        let onceCount = 0;
        mu.once("connect", () => { onceCount++; });
        // mu.store
        mu.store.set("visits", mu.store.get("visits", 0) + 1);
        // Utility actions
        mu.notify("Heads up", "Dragon spawned");
        mu.clear();
        mu.statusText("Ready");
        mu.log("checkpoint");
        mu.map.go("Inn");
        "##,
    )
    .unwrap();

    // Runtime trigger rewrites & restyles once, then auto-removes.
    let eff = js.on_line("Alert: fire");
    assert_eq!(eff.rewrite.as_deref(), Some("[!] fire"));
    assert_eq!(eff.fg.as_deref(), Some("#ff0000"));
    assert!(eff.bold);
    assert!(js.on_line("Alert: fire").rewrite.is_none(), "once trigger should be removed");

    // Runtime alias rewrites outgoing command.
    assert_eq!(js.on_send("gg everyone").as_deref(), Some("say good game everyone"));

    // Named timer ran only the replacement once.
    js.tick(Instant::now() + Duration::from_millis(100));
    assert_eq!(js.eval("timerRuns").unwrap().as_deref(), Some("1"));
    assert_eq!(js.eval("mu.timers().length").unwrap().as_deref(), Some("0"));

    // mu.once fires once.
    js.on_event("connect");
    js.on_event("connect");
    assert_eq!(js.eval("onceCount").unwrap().as_deref(), Some("1"));

    // GMCP state cache + disconnect clear.
    js.on_gmcp("Char.Vitals", r#"{"hp":88}"#);
    assert_eq!(js.eval("mu.getGmcp('char.vitals').hp").unwrap().as_deref(), Some("88"));
    js.on_event("disconnect");
    assert_eq!(js.eval("mu.getGmcp('char.vitals') === undefined").unwrap().as_deref(), Some("true"));

    // Context room, mcpActive, stripAnsi, store, and status summary.
    assert_eq!(js.eval("mu.map.room.name + ':' + mu.mcpActive + ':' + mu.store.get('visits')").unwrap().as_deref(), Some("Town Square:true:4"));
    assert_eq!(js.eval(r#"mu.stripAnsi("\x1b[31mred\x1b[0m")"#).unwrap().as_deref(), Some("red"));
    assert!(js.status_summary().unwrap().contains("Runtime aliases: 1"));

    let actions = js.take_actions();
    assert!(actions.contains(&ScriptAction::StoreSet { key: "visits".into(), value: Some(serde_json::json!(4)) }));
    assert!(actions.contains(&ScriptAction::Notify { title: "Heads up".into(), body: "Dragon spawned".into() }));
    assert!(actions.contains(&ScriptAction::ClearOutput));
    assert!(actions.contains(&ScriptAction::StatusText("Ready".into())));
    assert!(actions.contains(&ScriptAction::Log("checkpoint".into())));
    assert!(actions.contains(&ScriptAction::MapGo("Inn".into())));
}
