//! The sessions of Claude Code and Codex on this machine, in one model. docs/trace-model.md says where they are.
//!
//! A session has turns, a turn has steps, and a step is one thing that happened: a call and its result are one step.
//! Nothing here writes: files are opened to be read, databases with mode=ro. Nothing here draws either, and no text is
//! made safe for a terminal: that is done where it is shown.

pub mod claude;
pub mod codex;
pub mod combine;
pub mod text;

use std::collections::BTreeMap;
use std::path::PathBuf;

pub use text::Body;

/// Why a session or a list couldn't be read, in words for a person.
pub type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Harness {
    Claude,
    Codex,
}

impl Harness {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Harness::Claude => "claude",
            Harness::Codex => "codex",
        }
    }
}

/// How a session, a turn or a step stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Status {
    /// The record doesn't say.
    #[default]
    Unknown,
    /// At work now. Only when something says so that is still true: a session that merely has no end isn't running.
    Running,
    Done,
    Failed,
    /// Stopped by the person, or by the harness going away.
    Interrupted,
}

/// Where a session's records are. More than one can hold it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Place {
    /// Its log: .jsonl, or .jsonl.zst.
    pub file: Option<PathBuf>,
    /// Codex's folder, when the databases there know this thread too.
    pub database: Option<PathBuf>,
}

/// One session, as a list shows it. Everything that isn't known is empty or None.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionInfo {
    /// The harness's own id. For a subagent of Claude Code: its session's id, a slash, and the agent's id.
    pub id: String,
    pub harness: Option<Harness>,
    pub place: Place,
    /// The name it was given, or else the first thing that was asked. One line, at most 300 characters.
    pub title: String,
    /// Whether the title is a name that somebody or the harness gave it.
    pub named: bool,
    pub folder: String,
    pub branch: String,
    pub model: String,
    pub effort: String,
    pub status: Status,
    pub archived: bool,
    /// Unix seconds.
    pub started: Option<f64>,
    pub updated: f64,
    pub tokens: Option<u64>,
    /// US dollars, where the harness says it.
    pub cost: Option<f64>,
    /// The size of its log on the disk.
    pub bytes: u64,
    /// The session that started it.
    pub parent: Option<String>,
    pub agent: Option<AgentInfo>,
    /// How many sessions it started itself.
    pub children: usize,
}

/// What is known of a subagent, beside what every session has.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentInfo {
    /// A nickname, or the description it was started with.
    pub name: String,
    /// Its type or role: Explore, reviewer.
    pub kind: String,
    /// What it was asked, when that is known without opening it.
    pub task: String,
    /// The workflow run it is part of, and the phase of that.
    pub run: Option<String>,
    pub phase: String,
    /// The step of the parent that started it: a tool use's id in Claude Code, an item's id in Codex.
    pub call: Option<String>,
}

/// From one thing the person asked to the next.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Turn {
    pub id: String,
    /// What was asked, one line of at most 300 characters. "" when the turn wasn't started by a person.
    pub asked: String,
    pub status: Status,
    pub started: Option<f64>,
    /// Seconds.
    pub took: Option<f64>,
    /// Its first step, as a place in the session's steps. It goes on to the next turn's.
    pub first: usize,
    /// Why it failed.
    pub error: String,
}

/// One thing that happened.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    /// The same for this step whenever the session is read, also when it has grown: what is picked, folded, marked or
    /// noted is kept by it.
    pub id: String,
    pub what: What,
    pub status: Status,
    pub started: Option<f64>,
    /// Seconds.
    pub took: Option<f64>,
    /// The model that did it, when it is another than the session's.
    pub model: String,
    /// The records it was made from, first the call and then the result.
    pub from: Vec<Source>,
    /// Inside a sidechain or anything else that isn't the main line of the session.
    pub aside: bool,
}

/// One record, to show it as it is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    /// A line of the session's log, from this byte on. In a .zst it counts the unpacked bytes.
    Line { at: u64, len: u64 },
    /// An item of Codex's thread_items.
    Item { ordinal: i64 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Who {
    Person,
    #[default]
    Agent,
    /// Another agent, or a program that talks in the person's place.
    Other,
}

/// What a step is. Texts are cut in the middle when they are long: Trace::full has all of one step.
#[derive(Clone, Debug, PartialEq)]
pub enum What {
    Said {
        who: Who,
        /// Markdown.
        text: Body,
        pictures: Vec<Picture>,
    },
    Thought {
        /// Empty when the harness kept it to itself.
        text: Body,
    },
    Ran {
        /// The command as it was typed, without the shell around it.
        command: String,
        folder: String,
        /// Why, in the agent's words.
        about: String,
        exit: Option<i64>,
        /// Both together where the harness doesn't tell them apart.
        output: Body,
        errors: Body,
        /// It went on after the step had ended.
        background: bool,
    },
    Edited {
        files: Vec<FileChange>,
        /// What the tool said, when that isn't only that it worked.
        said: Body,
    },
    /// Read or listed files.
    Read {
        paths: Vec<String>,
        /// The first line and how many, when it was a part of one.
        lines: Option<(u64, u64)>,
        text: Body,
        pictures: Vec<Picture>,
    },
    /// Looked for something in files.
    Searched {
        query: String,
        place: String,
        /// How many were found, when that is said.
        found: Option<u64>,
        text: Body,
    },
    /// Searched the web, or read a page of it.
    Web {
        /// The query, or the address.
        query: String,
        results: Vec<Link>,
        text: Body,
    },
    /// The agent asked the person.
    Asked { questions: Vec<Question> },
    /// Started another agent, or heard from one or wrote to one.
    Agent {
        /// started, messaged, waited, stopped, reported
        verb: String,
        name: String,
        kind: String,
        /// What it was asked or told.
        task: Body,
        model: String,
        /// The ids of the sessions it is about, as in SessionInfo.
        sessions: Vec<String>,
        /// What it gave back.
        result: Body,
    },
    /// A run of many agents. The agents are the sessions whose AgentInfo has this run.
    Workflow {
        name: String,
        run: String,
        script: Body,
        result: Body,
        /// How many agents it has and how many are at work. A source leaves them 0: the list of sessions knows.
        agents: (usize, usize),
    },
    /// A line over what follows. No source gives it: the reader's own pages have them.
    Heading { text: String, more: String },
    /// The list of things to do, as it was after this step.
    Plan { items: Vec<(Status, String)>, text: Body },
    /// Any other tool.
    Tool {
        /// The MCP server, or "".
        server: String,
        name: String,
        /// JSON, or as it was given.
        input: Body,
        output: Body,
        pictures: Vec<Picture>,
    },
    /// Something the harness put in: a reminder, a hook's output, a file that was changed. kind is one or two words.
    Context { kind: String, text: Body },
    /// What came before was summed up.
    Compacted { text: Body },
    /// Something that happened to the session: a hook, a model switched, a turn given up. One line.
    Note { kind: String, text: Body },
    /// The harness's own bookkeeping, only shown when asked for.
    Bookkeeping { kind: String },
    /// A record this version doesn't know.
    Unknown { kind: String, text: Body },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileChange {
    pub path: String,
    /// Where it was moved to.
    pub moved: Option<String>,
    pub kind: ChangeKind,
    pub hunks: Vec<Hunk>,
    pub added: usize,
    pub removed: usize,
    /// Not all of its hunks are here.
    pub cut: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    #[default]
    Changed,
    Deleted,
}

/// Lines that go together. The numbers are None when the record doesn't say where in the file they are.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hunk {
    pub old: Option<usize>,
    pub new: Option<usize>,
    /// ' ', '-' or '+', and the line without its end.
    pub lines: Vec<(char, String)>,
}

impl Step {
    /// Its bodies.
    fn bodies(&self) -> [Option<&Body>; 2] {
        match &self.what {
            What::Said { text, .. }
            | What::Thought { text }
            | What::Read { text, .. }
            | What::Searched { text, .. }
            | What::Web { text, .. }
            | What::Plan { text, .. }
            | What::Context { text, .. }
            | What::Compacted { text }
            | What::Note { text, .. }
            | What::Unknown { text, .. }
            | What::Edited { said: text, .. } => [Some(text), None],
            What::Ran { output, errors, .. } => [Some(output), Some(errors)],
            What::Agent { task, result, .. } => [Some(task), Some(result)],
            What::Workflow { script, result, .. } => [Some(script), Some(result)],
            What::Tool { input, output, .. } => [Some(input), Some(output)],
            What::Asked { .. } | What::Heading { .. } | What::Bookkeeping { .. } => [None, None],
        }
    }

    /// Whether some of its texts aren't all here. Trace::full has them.
    #[must_use]
    pub fn is_cut(&self) -> bool {
        let files = matches!(&self.what, What::Edited { files, .. } if files.iter().any(|f| f.cut));
        files || self.bodies().into_iter().flatten().any(|b| b.cut > 0)
    }

    /// Whether any of its texts fits.
    pub fn any_text(&self, fits: &mut dyn FnMut(&str) -> bool) -> bool {
        if self.bodies().into_iter().flatten().any(|b| fits(&b.head) || fits(&b.tail)) {
            return true;
        }
        match &self.what {
            What::Ran { command, about, .. } => fits(command) || fits(about),
            What::Edited { files, .. } => files.iter().any(|f| {
                let moved = f.moved.as_deref().is_some_and(&mut *fits);
                moved || fits(&f.path) || f.hunks.iter().flat_map(|h| &h.lines).any(|l| fits(&l.1))
            }),
            What::Read { paths, .. } => paths.iter().any(|p| fits(p)),
            What::Searched { query, place, .. } => fits(query) || fits(place),
            What::Web { query, results, .. } => {
                fits(query) || results.iter().any(|l| fits(&l.title) || fits(&l.url) || fits(&l.text))
            }
            What::Asked { questions } => questions.iter().any(|q| {
                fits(&q.text) || q.options.iter().any(|o| fits(&o.0) || fits(&o.1)) || q.answers.iter().any(|a| fits(a))
            }),
            What::Agent { name, kind, model, .. } => fits(name) || fits(kind) || fits(model),
            What::Workflow { name, run, .. } => fits(name) || fits(run),
            What::Plan { items, .. } => items.iter().any(|i| fits(&i.1)),
            What::Tool { server, name, .. } => fits(server) || fits(name),
            What::Context { kind, .. }
            | What::Note { kind, .. }
            | What::Bookkeeping { kind }
            | What::Unknown { kind, .. } => fits(kind),
            What::Heading { text, more } => fits(text) || fits(more),
            What::Said { .. } | What::Thought { .. } | What::Compacted { .. } => false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Picture {
    /// Like image/png, or "".
    pub kind: String,
    /// How many bytes the picture has, when that is known.
    pub bytes: Option<u64>,
    /// The file it is in. None when it is only in the record: Trace::picture gives its bytes.
    pub path: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Link {
    pub title: String,
    pub url: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Question {
    /// A word or two over it.
    pub header: String,
    pub text: String,
    /// The label, and what it means.
    pub options: Vec<(String, String)>,
    /// What was chosen or typed. Empty when nobody answered.
    pub answers: Vec<String>,
}

/// What a session came to, as far as the harness counts it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Totals {
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    pub thinking: u64,
    pub cost: Option<f64>,
    /// How much of the model's window was in use at the end, and how large that is.
    pub window: Option<(u64, u64)>,
    /// Seconds at work, when that is said.
    pub took: Option<f64>,
}

/// What reading a session gives, in parts. first and turns' first are places in all of the session's steps as they are
/// after this part.
#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    /// The last steps, before anything else is read, so that there is something to show. Given at most once, and only
    /// when reading everything takes long enough to notice. The turns are the ones of these steps.
    End { steps: Vec<Step>, turns: Vec<Turn> },
    /// Everything there is now. It takes the place of End.
    All { steps: Vec<Step>, turns: Vec<Turn>, totals: Totals },
    /// The session went on: these take the place of every step from this one on, and the turns of all turns. A step
    /// whose result has come is among them, so from can be some way back.
    More { from: usize, steps: Vec<Step>, turns: Vec<Turn>, totals: Totals },
}

/// A session that is open. It is used from one thread.
pub trait Trace: Send {
    /// What is known of it now. It can say more than the list did.
    fn info(&self) -> &SessionInfo;

    /// Read all of it. give gets the parts as they come, and says false when nobody wants the rest.
    fn read(&mut self, give: &mut dyn FnMut(Part) -> bool) -> Result<()>;

    /// What has come since it was last read. None when nothing has. It is asked for some ten times a second, so
    /// looking whether anything has changed has to be cheap.
    fn follow(&mut self) -> Result<Option<Part>>;

    /// A step with all of its texts, however long they are.
    fn full(&mut self, step: &Step) -> Result<Step>;

    /// A record as it was written: JSON, not laid out.
    fn raw(&mut self, from: &Source) -> Result<String>;

    /// The bytes of a step's picture, by its place among that step's pictures.
    fn picture(&mut self, step: &Step, n: usize) -> Result<Vec<u8>>;

    /// Record types that aren't known, with how many there are of each, for ct doctor.
    fn unknown(&self) -> BTreeMap<String, usize>;
}

/// Sessions that were found, and what couldn't be read.
#[derive(Clone, Debug, Default)]
pub struct Listed {
    pub sessions: Vec<SessionInfo>,
    pub trouble: Vec<String>,
}

/// Where the harnesses keep things, and where ct may keep what it wants to remember.
#[derive(Clone, Debug, Default)]
pub struct Homes {
    /// ~/.claude, or CLAUDE_CONFIG_DIR.
    pub claude: PathBuf,
    /// ~/.codex, or CODEX_HOME.
    pub codex: PathBuf,
    /// ct's own cache folder. It may not be there yet.
    pub cache: PathBuf,
}

/// Open a session to read it.
///
/// # Errors
/// When it isn't there any more, or can't be read.
pub fn open(homes: &Homes, info: &SessionInfo) -> Result<Box<dyn Trace>> {
    match info.harness {
        Some(Harness::Claude) => claude::open(homes, info),
        Some(Harness::Codex) => codex::open(homes, info),
        None => Err("nobody knows which agent this session is from".into()),
    }
}
