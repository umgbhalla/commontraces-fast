//! Made-up steps, some of each kind, for the snapshots and for examples/steps.rs.

use ct_trace::*;

pub const FOLDER: &str = "/home/mia/gate";

pub fn of(what: What) -> Step {
    Step {
        id: "s1".into(),
        what,
        status: Status::Done,
        started: Some(1000.0),
        took: None,
        model: String::new(),
        from: vec![],
        aside: false,
    }
}

fn how(status: Status, took: f64, what: What) -> Step {
    Step { status, took: Some(took), ..of(what) }
}

fn say(who: Who, text: &str) -> Step {
    of(What::Said { who, text: text.into(), pictures: vec![] })
}

fn ran(command: &str, about: &str, exit: i64, took: f64, output: &str, errors: &str) -> Step {
    let status = if exit == 0 { Status::Done } else { Status::Failed };
    how(
        status,
        took,
        What::Ran {
            command: command.into(),
            folder: FOLDER.into(),
            about: about.into(),
            exit: Some(exit),
            output: output.into(),
            errors: errors.into(),
            background: false,
        },
    )
}

fn change(path: &str, kind: ChangeKind, diff: &str) -> FileChange {
    let hunks = text::hunks(diff);
    let count = |sign| hunks.iter().flat_map(|h| &h.lines).filter(|l| l.0 == sign).count();
    let (added, removed) = (count('+'), count('-'));
    FileChange { path: path.into(), kind, added, removed, hunks, moved: None, cut: false }
}

fn edited(files: Vec<FileChange>) -> Step {
    of(What::Edited { files, said: Body::default() })
}

fn numbered(n: usize, line: impl Fn(usize) -> String) -> String {
    (1..=n).map(|i| line(i) + "\n").collect()
}

const LEASE: &str = r#"@@ -36,14 +36,15 @@ impl Gate {
     /// Opens when the lease is still good.
     pub fn open(&self, now: Instant) -> Result<Pass, Shut> {
         let lease = self.lease.read();
         let who = lease.owner();
         // an old lease opens nothing
-        if lease.age() > MAX {
+        if lease.expired(now) {
             return Err(Shut::Expired);
         }
-        Ok(Pass::new(who))
+        let pass = Pass::new(who).until(lease.end());
+        Ok(pass)
     }

     fn close(&mut self) {
@@ -120,6 +121,4 @@ mod tests {
     #[test]
     fn shut_when_late() {
-        // the clock can't be moved in here
-        std::thread::sleep(MAX);
         assert!(gate().open(later()).is_err());
     }
"#;

const SAID: &str = r#"The test fails because of **one line** in [gate.rs](/home/mia/gate/src/gate.rs:41): it asks how old the lease is, and not whether it has *ended*. See [the lease rules](https://example.org/leases) or https://example.org/clock.

## What I'd change

1. Ask the lease itself: `lease.expired(now)`.
2. Let the pass end with the lease:
   - `Pass::until` is new
   - the old constructor stays, because three other places use it and none of them knows when its lease will end
3. Take the sleep out of the test

```rust
fn expired(&self, now: Instant) -> bool {
    now >= self.end // not >: the end isn't part of it
}
```

| Case | Before | After | Why |
|:--|:-:|--:|---|
| fresh | opens | opens | |
| late | opens | **shut** | the age was counted from the last renewal, not from the start of the lease |
| never leased | panics | shut | `None` is no lease |

> A lease that ends now has ended.

- [x] found the reason
- [ ] fix it
First line of a last word,
and a second one on its own.
"#;

/// The kinds, each with its steps.
pub fn all() -> Vec<(&'static str, Vec<Step>)> {
    let cargo = numbered(60, |i| format!("   Compiling part-{i} v0.1.{i}"));
    let failed = format!(
        "{cargo}\x1b[1mrunning 14 tests\x1b[0m\ntest open ... ok\ntest late ... \x1b[31mFAILED\x1b[0m\n\nfailures:\n\n---- late stdout ----\nthread 'late' panicked at src/gate.rs:131:9:\nassertion failed: gate().open(later()).is_err()\nnote: run with RUST_BACKTRACE=1 to see where\n\nfailures:\n    late\n\ntest result: FAILED. 13 passed; 1 failed; 0 ignored; finished in 6.02s\n"
    );
    let person = "The gate opens for a lease that has ended. Fix it, and tell me why the tests didn't see it.";
    let mut cut = ran("seq 1 200000", "", 0, 0.3, "", "");
    if let What::Ran { output, .. } = &mut cut.what {
        *output = Body::new(&numbered(200_000, |i| i.to_string()), 200);
    }
    let mut going = ran("cargo watch -x test", "Run the tests on every change", 0, 0.0, "", "");
    (going.status, going.took, going.started) = (Status::Running, None, Some(1000.0));
    if let What::Ran { exit, background, .. } = &mut going.what {
        (*exit, *background) = (None, true);
    }
    let mut other_model = say(Who::Agent, "Done: the gate asks the lease now.");
    other_model.aside = true;
    let picture = Picture { kind: "image/png".into(), bytes: Some(120_300), path: Some("/home/mia/shot.png".into()) };
    vec![
        (
            "person",
            vec![
                say(Who::Person, person),
                say(Who::Person, &format!("Here is the log:\n\n{}", numbered(40, |i| format!("  {i:02}:00 the gate opened")))),
                of(What::Said { who: Who::Person, text: "Like this".into(), pictures: vec![picture.clone()] }),
                say(Who::Other, "# Review\nRead the diff of the gate and say what is **wrong**."),
            ],
        ),
        ("agent-said", vec![say(Who::Agent, SAID), other_model]),
        (
            "ran",
            vec![
                ran("cargo test -p gate", "Run the tests of the gate", 101, 8.2, &failed, ""),
                ran("cargo test -p gate late", "", 0, 3.4, "running 1 test\ntest late ... ok\n\ntest result: ok. 1 passed\n", ""),
                ran("cd /home/mia/gate && git status --short", "", 0, 0.1, "", ""),
                ran(
                    "for f in src/*.rs; do\n  # one at a time\n  wc -l \"$f\" | tee -a /tmp/count\ndone\necho done",
                    "Count the lines",
                    0,
                    0.2,
                    &numbered(30, |i| format!("{:>7} src/part{i}.rs", i * 31)),
                    "",
                ),
                ran("npm run build", "", 2, 75.0, "10%\r50%\r100%\n", "npm ERR! missing script: build\nnpm ERR! see the log\n"),
                ran("rg -n lease docs", "", 1, 0.1, "", ""),
                cut,
                going,
                how(Status::Interrupted, 124.0, What::Ran {
                    command: "cargo bench".into(),
                    folder: "/home/mia/gate/bench".into(),
                    about: String::new(),
                    exit: None,
                    output: "warming up\n".into(),
                    errors: Body::default(),
                    background: false,
                }),
            ],
        ),
        (
            "edited",
            vec![
                edited(vec![change("/home/mia/gate/src/gate.rs", ChangeKind::Changed, LEASE)]),
                edited(vec![change(
                    "/home/mia/gate/web/lease.ts",
                    ChangeKind::Added,
                    &format!("@@ -0,0 +1,30 @@\n+export type Lease = {{ end: number }};\n{}", numbered(29, |i| format!("+export const part{i} = \"{i}\";"))),
                )]),
                edited(vec![
                    change("/home/mia/gate/src/pass.rs", ChangeKind::Changed, "@@ -3,2 +3,2 @@\n-    end: Option<Instant>,\n+    end: Instant,\n     who: Name,\n"),
                    change("/home/mia/gate/src/old.rs", ChangeKind::Deleted, "@@ -1,2 +0,0 @@\n-//! Not used.\n-mod x;\n"),
                    FileChange {
                        moved: Some("/home/mia/gate/docs/leases.md".into()),
                        ..change("/home/mia/gate/LEASES.md", ChangeKind::Changed, "")
                    },
                ]),
                edited((1..=20).map(|i| change(&format!("/home/mia/gate/src/part{i}.rs"), ChangeKind::Changed, "@@ -1 +1 @@\n-use old;\n+use new;\n")).collect()),
                edited(vec![FileChange { cut: true, hunks: text::hunks("@@ @@\n-let a = 1;\n+let a = 2;\n"), added: 1, removed: 1, path: "notes.txt".into(), ..FileChange::default() }]),
                Step {
                    status: Status::Failed,
                    ..of(What::Edited {
                        files: vec![change("/home/mia/gate/src/gate.rs", ChangeKind::Changed, "")],
                        said: "The text to replace isn't in the file.".into(),
                    })
                },
            ],
        ),
        (
            "read",
            vec![
                of(What::Read {
                    paths: vec!["/home/mia/gate/src/gate.rs".into()],
                    lines: Some((36, 4)),
                    text: "    /// Opens when the lease is still good.\n    pub fn open(&self) -> bool {\n        true\n    }\n".into(),
                    pictures: vec![],
                }),
                of(What::Read { paths: vec!["/home/mia/gate/Cargo.toml".into()], lines: None, text: "     1→[package]\n     2→name = \"gate\"\n".into(), pictures: vec![] }),
                of(What::Read { paths: ["src/a.rs", "src/b.rs", "/etc/hosts"].map(String::from).to_vec(), lines: None, text: "a\nb\n".into(), pictures: vec![] }),
                of(What::Read { paths: vec!["/home/mia/shot.png".into()], lines: None, text: Body::default(), pictures: vec![picture.clone()] }),
                Step { status: Status::Failed, ..of(What::Read { paths: vec!["/home/mia/gate/a/long/way/down/into/the/folders/of/this/project/there/is/nothing/here.rs".into()], lines: None, text: "File does not exist.".into(), pictures: vec![] }) },
            ],
        ),
        (
            "searched",
            vec![
                of(What::Searched { query: "lease\\.(age|end)\\(".into(), place: "/home/mia/gate/src".into(), found: Some(12), text: "src/gate.rs:41:if lease.age() > MAX {\nsrc/pass.rs:9:lease.end()\n".into() }),
                of(What::Searched { query: "**/*.lock".into(), place: FOLDER.into(), found: Some(0), text: Body::default() }),
            ],
        ),
        (
            "web",
            vec![how(Status::Done, 2.3, What::Web {
                query: "how long should a lease be".into(),
                results: vec![
                    Link { title: "Leases, explained".into(), url: "https://example.org/leases".into(), text: "A lease is a lock that ends by itself.  Choose it longer than the longest pause.".into() },
                    Link { title: String::new(), url: "https://example.org/clock".into(), text: String::new() },
                ],
                text: "Longer than the longest pause of the one who holds it.".into(),
            })],
        ),
        (
            "asked",
            vec![
                how(Status::Done, 95.0, What::Asked { questions: vec![
                    Question {
                        header: "Lease".into(),
                        text: "What should happen to a pass when its lease ends while the gate is still open?".into(),
                        options: vec![("Shut the gate".into(), "Whoever is inside is let out first, and nobody else comes in".into()), ("Let it be".into(), "The next one is asked again".into())],
                        answers: vec!["Shut the gate".into()],
                    },
                    Question { header: "Name".into(), text: "What is it called?".into(), options: vec![("Pass".into(), String::new()), ("Ticket".into(), String::new())], answers: vec!["Token, as in the docs".into()] },
                ] }),
                of(What::Asked { questions: vec![Question { text: "Go on?".into(), options: vec![("Yes".into(), String::new())], ..Question::default() }] }),
            ],
        ),
        (
            "agent",
            vec![
                how(Status::Done, 124.0, What::Agent { verb: "started".into(), name: "check the lease code".into(), kind: "reviewer".into(), task: "Read src/gate.rs and look for **clock** mistakes.\n\n- the end\n- the renewal".into(), model: "opus".into(), sessions: vec!["a".into()], result: "## Found\nOne: line 41 asks for the age.".into() }),
                how(Status::Failed, 12.0, What::Agent { verb: "started".into(), name: String::new(), kind: "Explore".into(), task: "Find where passes are made".into(), model: "haiku".into(), sessions: vec!["b".into()], result: "API error: overloaded".into() }),
                of(What::Agent { verb: "messaged".into(), name: "Kepler".into(), kind: String::new(), task: "Leave the clock alone.".into(), model: String::new(), sessions: vec!["b".into()], result: Body::default() }),
                how(Status::Done, 64.0, What::Agent { verb: "waited".into(), name: String::new(), kind: String::new(), task: Body::default(), model: String::new(), sessions: vec!["b".into(), "c".into(), "d".into()], result: Body::default() }),
                Step { status: Status::Running, ..of(What::Agent { verb: "started".into(), name: "write the docs".into(), kind: "general-purpose".into(), task: "Write down how leases end, for people who have never seen the gate".into(), model: "sonnet".into(), sessions: vec!["e".into()], result: Body::default() }) },
            ],
        ),
        ("workflow", vec![how(Status::Done, 4320.0, What::Workflow { agents: (4, 0), name: "review-changes".into(), run: "wf_12".into(), script: "const found = await agent('look')\nreturn { found }\n".into(), result: "{\"found\": 3, \"worst\": {\"file\": \"src/gate.rs\", \"line\": 41}}".into() })]),
        (
            "plan",
            vec![
                of(What::Plan {
                    items: [(Status::Done, "Find the reason"), (Status::Running, "Ask the lease whether it has ended"), (Status::Unknown, "Take the sleep out of the test"), (Status::Failed, "Measure it")].map(|(s, t)| (s, t.to_owned())).to_vec(),
                    text: Body::default(),
                }),
                of(What::Plan { items: (1..=15).map(|i| (if i < 9 { Status::Done } else { Status::Unknown }, format!("Part {i} of the work"))).collect(), text: Body::default() }),
                of(What::Plan { items: vec![], text: "# The plan\n1. Fix it\n2. Test it".into() }),
            ],
        ),
        (
            "tool",
            vec![
                how(Status::Done, 1.4, What::Tool { server: "tracker".into(), name: "create_issue".into(), input: r#"{"title": "Gate opens late", "team": "Atlas", "labels": ["bug", "gate"], "body": "It opens.\nIt shouldn't.", "links": [{"url": "https://example.org/1", "kind": "log"}], "draft": false, "due": null}"#.into(), output: r#"{"id": "ORB-12", "url": "https://example.org/ORB-12", "history": [], "count": 3}"#.into(), pictures: vec![] }),
                Step { status: Status::Failed, ..of(What::Tool { server: String::new(), name: "Notebook".into(), input: "{}".into(), output: "no kernel\nstart one first".into(), pictures: vec![] }) },
                of(What::Tool { server: "browser".into(), name: "screenshot".into(), input: r#"{"tab": 4}"#.into(), output: Body::default(), pictures: vec![Picture { kind: "image/jpeg".into(), ..Picture::default() }] }),
            ],
        ),
        (
            "harness",
            vec![
                of(What::Thought { text: "The age is counted from the renewal.\nSo a lease that is renewed often never ends.".into() }),
                of(What::Thought { text: Body::default() }),
                of(What::Context { kind: "file changed".into(), text: "src/gate.rs was changed by the person:\n41 if lease.expired(now) {".into() }),
                of(What::Compacted { text: "The gate opened late. We found line 41.\n\n## Left to do\n- the test".into() }),
                of(What::Note { kind: "model".into(), text: "opus from here on".into() }),
                Step { status: Status::Failed, ..of(What::Note { kind: "turn".into(), text: "the usage limit was reached".into() }) },
                of(What::Bookkeeping { kind: "queue-operation".into() }),
                of(What::Unknown { kind: "hologram".into(), text: r#"{"type": "hologram", "depth": 3}"#.into() }),
            ],
        ),
    ]
}

/// The order things happen in, for a page that reads like a session.
#[allow(dead_code)]
pub fn session() -> Vec<Step> {
    let all = all();
    let pick = |kind: &str, n: usize| all.iter().find(|k| k.0 == kind).map(|k| k.1[n].clone());
    [
        ("person", 0),
        ("harness", 2),
        ("harness", 0),
        ("searched", 0),
        ("read", 0),
        ("read", 1),
        ("ran", 0),
        ("plan", 0),
        ("agent-said", 0),
        ("asked", 0),
        ("edited", 0),
        ("ran", 1),
        ("agent", 0),
        ("agent", 1),
        ("agent", 4),
        ("tool", 0),
        ("web", 0),
        ("ran", 3),
        ("edited", 2),
        ("ran", 4),
        ("harness", 3),
        ("ran", 7),
        ("edited", 5),
        ("edited", 1),
        ("agent-said", 1),
        ("person", 2),
    ]
    .into_iter()
    .filter_map(|(kind, n)| pick(kind, n))
    .collect()
}
