//! The ops of conformance/ops.py, answered by the Rust.

use std::collections::{BTreeSet, HashSet};

use ct_core::convert::{ConvertError, detect_and_convert, has_reply};
use ct_core::json::{self, Style, Value, dumps, dumps_plain};
use ct_core::redact::{Redactor, json_rows, scan_secrets, text_fields, unsafe_value};
use ct_core::{dict, model, pictures, rules, trace, unicode};

/// Stands for every error whose words don't matter.
const ANY: &str = "!";
const ID: &str = "0000000000000000";

fn any(_: impl std::error::Error) -> String {
    ANY.into()
}

fn convert_error(e: ConvertError) -> String {
    if let ConvertError::Unrecognised(s) = e { s.into() } else { ANY.into() }
}

fn red(r: &Redactor, out: &str) -> json::Map {
    let findings: Vec<Value> =
        r.findings.iter().map(|f| vec![f.rule.as_str(), f.kind.name(), &f.label].into()).collect();
    let replaced: Vec<Value> = r
        .replaced()
        .map(|x| {
            vec![Value::from(x.placeholder.as_str()), x.value.as_str().into(), x.kind.name().into(), x.times.into()]
                .into()
        })
        .collect();
    dict! { "out" => out, "findings" => findings, "replaced" => replaced }
}

fn hits(text: &str) -> Result<Value, String> {
    let hits = scan_secrets(text).map_err(any)?;
    Ok(hits
        .into_iter()
        .map(|h| Value::from(vec![Value::from(h.rule), h.label.into(), h.line.into()]))
        .collect::<Vec<_>>()
        .into())
}

fn strings(v: &Value) -> Vec<String> {
    v.as_list().unwrap_or_default().iter().map(Value::py_str).collect()
}

/// One op's answer, or its error: the message where the Python's words are kept, "!" for any other.
pub fn run(op: &str, args: &[Value]) -> Result<Value, String> {
    let arg = |i: usize| args.get(i).unwrap_or(&Value::Null);
    let text = arg(0).as_str().unwrap_or_default();
    Ok(match op {
        "json" => {
            let v = json::loads(text).map_err(any)?;
            vec![
                dumps_plain(&v),
                dumps(&v, Style::ASCII),
                dumps(&v, Style::ASCII.compact()),
                dumps(&v, Style { sort: true, ..Style::ASCII }.indented(1)),
                v.py_str(),
            ]
            .into()
        }
        "find" => {
            let place = |i: usize| Value::from(unicode::len(&text[..i]));
            rules::find(text, false)
                .iter()
                .map(|h| vec![place(h.start), place(h.end), h.value.into(), h.rule.id.into()].into())
                .collect::<Vec<Value>>()
                .into()
        }
        "apply_rules" => {
            let mut r = Redactor::new();
            let out = r.apply_rules(text, arg(1).as_str().unwrap_or_default());
            red(&r, &out).into()
        }
        "clean" => {
            let mut r = Redactor::new();
            let out = r.apply_structured(text).map_err(any)?;
            red(&r, &out).into()
        }
        "apply_values" => {
            let values: Vec<(String, String)> = arg(1)
                .as_list()
                .unwrap_or_default()
                .iter()
                .map(strings)
                .map(|v| (v[0].clone(), v[1].clone()))
                .collect();
            let mut r = Redactor::new();
            let out = r.apply_values(text, &values, "privacy-filter", arg(2).truthy()).map_err(any)?;
            red(&r, out.as_deref().unwrap_or(text)).into()
        }
        "apply_secrets" => {
            let mut r = Redactor::new();
            let out = r.apply_secrets(text, &strings(arg(1)), "gitleaks").map_err(any)?;
            red(&r, out.as_deref().unwrap_or(text)).into()
        }
        "scan_secrets" => hits(text)?,
        "fields" => {
            let fields = text_fields(text, arg(1).truthy()).map_err(any)?.1;
            fields
                .into_iter()
                .map(|f| vec![Value::from(f.row), f.key.into(), f.text.into()].into())
                .collect::<Vec<Value>>()
                .into()
        }
        "convert" => {
            let s = detect_and_convert(text, args.len() < 2 || arg(1).truthy()).map_err(convert_error)?;
            let said = trace::session_text(&s.msgs);
            dict! {
                "harness" => s.harness.clone(), "model" => s.model.clone(),
                "sts" => trace::to_sts(&s.harness, &s.model, &s.msgs, "a name", ID),
                "sha" => trace::msgs_sha(&s.msgs).map_err(any)?,
                "asked" => trace::asked_json(&trace::asked(&s.msgs, 40, 300)),
                "replies" => s.msgs.iter().map(has_reply).collect::<Vec<_>>(),
                "text" => said.as_str(), "junk" => trace::not_a_session(&said),
                "pictures" => pictures::attachments(&s.msgs).count(),
            }
            .into()
        }
        "session" => {
            let s = detect_and_convert(text, true).map_err(convert_error)?;
            let mut r = Redactor::new();
            let out = r.apply_structured(&trace::to_sts(&s.harness, &s.model, &s.msgs, "", ID)).map_err(any)?;
            let again = detect_and_convert(&out, true).map_err(convert_error)?.msgs;
            let mut d = red(&r, &out);
            d.insert("left".into(), hits(&out)?);
            d.insert("sha".into(), trace::msgs_sha(&again).map_err(any)?.into());
            d.into()
        }
        "drop_pictures" => {
            let numbers: Option<BTreeSet<usize>> =
                arg(1).as_list().map(|l| l.iter().filter_map(|n| usize::try_from(n.as_i64()?).ok()).collect());
            pictures::drop_pictures(text, numbers.as_ref(), "taken out before publishing", ID)
                .map_err(convert_error)?
                .0
                .into()
        }
        "not_a_session" => {
            let times = arg(1).as_i64().and_then(|n| usize::try_from(n).ok()).unwrap_or(1);
            trace::not_a_session(&text.repeat(times)).into()
        }
        "how_big" => trace::how_big(u64::try_from(arg(0).as_i64().ok_or(ANY)?).map_err(any)?).into(),
        "thanks" => {
            let n = |v: &Value| v.as_i64().and_then(|n| u64::try_from(n).ok()).unwrap_or(0);
            let done: Vec<_> = arg(0)
                .as_list()
                .unwrap_or_default()
                .iter()
                .filter_map(Value::as_list)
                .map(|p| (n(&p[0]), n(&p[1])))
                .collect();
            trace::thanks(&done).into()
        }
        "placeholder_label" => model::placeholder_label(text).into(),
        "unsafe_value" => unsafe_value(text).into(),
        "model_kept" => {
            let names: HashSet<String> = strings(arg(2)).into_iter().collect();
            model::model_kept(text, &arg(1).py_str(), &names, &arg(3).py_str()).into()
        }
        "model_findings" => {
            let tags: Vec<model::Tag> = arg(1)
                .as_list()
                .unwrap_or_default()
                .iter()
                .filter_map(Value::as_list)
                .map(|t| model::Tag { text: t[0].py_str(), label: t[1].py_str(), score: t[2].as_f64().unwrap_or(0.0) })
                .collect();
            let model::Findings { sure, unsure } =
                model::model_findings(text, &tags, arg(2).as_f64().unwrap_or(0.0)).map_err(any)?;
            let unsure: Vec<Value> = unsure
                .into_iter()
                .map(|u| {
                    dict! {
                        "text" => u.text, "label" => u.label, "score" => u.score, "times" => u.times, "why" => u.why
                    }
                    .into()
                })
                .collect();
            let sure: Vec<Value> = sure.into_iter().map(|(v, l)| vec![v, l].into()).collect();
            dict! { "sure" => sure, "unsure" => unsure }.into()
        }
        "rules" => rules::rules_json(),
        "chars" => {
            let from = u32::try_from(arg(0).as_i64().unwrap_or(0)).map_err(any)?;
            let count = u32::try_from(arg(1).as_i64().unwrap_or(0)).map_err(any)?;
            let bit = |b: bool| if b { '1' } else { '0' };
            (from..from + count)
                .map(|n| char::from_u32(n).unwrap_or('?'))
                .map(|c| {
                    [
                        unicode::is_word(c),
                        unicode::is_alpha(c),
                        unicode::is_digit(c),
                        unicode::is_decimal(c),
                        unicode::is_space(c),
                        unicode::is_printable(c),
                        unicode::is_space(c),
                    ]
                    .map(bit)
                    .iter()
                    .collect::<String>()
                })
                .collect::<Vec<_>>()
                .into()
        }
        "rows" => matches!(json_rows(text).map_err(any)?, ct_core::redact::Rows::Text).into(),
        _ => return Err(format!("no op {op}")),
    })
}

/// Replays a file of cases. Returns how many there were and a line for each that differs.
#[must_use]
pub fn replay(cases: &str) -> (usize, Vec<String>) {
    let (mut n, mut wrong) = (0, Vec::new());
    for line in cases.lines() {
        n += 1;
        let case = json::loads(line).unwrap_or_default();
        let (op, args) = (case.at("op").py_str(), case.at("args").as_list().unwrap_or_default());
        let got = run(&op, args);
        let want = case.as_dict().and_then(|d| d.get("ok")).ok_or_else(|| case.at("err").py_str());
        let same = match (&got, &want) {
            // Compared as text: NaN isn't equal to itself, and the order of keys matters.
            (Ok(a), Ok(b)) => dumps(a, Style::ASCII) == dumps(b, Style::ASCII),
            (Err(a), Err(b)) => a == b,
            _ => false,
        };
        if !same {
            wrong.push(explain(&op, args, got, want));
        }
    }
    (n, wrong)
}

fn explain(op: &str, args: &[Value], got: Result<Value, String>, want: Result<&Value, String>) -> String {
    let show = |v: Result<String, String>| v.unwrap_or_else(|e| format!("error: {e}"));
    let (got, want) = (show(got.map(|v| dumps(&v, Style::ASCII))), show(want.map(|v| dumps(v, Style::ASCII))));
    let at = got.bytes().zip(want.bytes()).take_while(|(a, b)| a == b).count().saturating_sub(60);
    let cut = |s: &str| s.get(at..).unwrap_or("").chars().take(240).collect::<String>();
    let args: String = dumps(&args.to_vec().into(), Style::ASCII).chars().take(1500).collect();
    format!("{op} {args}\n   rust: {}\n python: {}", cut(&got), cut(&want))
}
