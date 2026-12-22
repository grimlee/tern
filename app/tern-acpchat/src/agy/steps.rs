//! The visible part of an Antigravity child's compact transcript. Project
//! text and tools directly: these are observations, not live ACP requests,
//! resource links, terminal handles or instructions to load local files.

use jiff::Timestamp;
use serde::{Deserialize, Deserializer, de::Error};
use serde_json::{Map, Value};
use stencil_acp::acp;

use crate::{
	model::{Block, Entry, Tone, Tool, ToolStatus, Turn, TurnStatus},
	transcript::Transcript,
};

/// A child log record; system and hidden metadata never reach the view.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Step {
	PlannerResponse {
		step_index: u64,
		#[serde(deserialize_with = "timestamp")]
		created_at: u64,
		#[serde(default)]
		status:     String,
		content:    Option<String>,
		#[serde(default)]
		tool_calls: Vec<Call>,
	},
	Generic {
		step_index: u64,
		status:     String,
		content:    Option<String>,
		error:      Option<Value>,
	},
	ErrorMessage {
		content: Option<String>,
		error:   Option<Value>,
	},
	SystemMessage {
		content: Option<String>,
	},
	#[serde(other)]
	Ignored,
}

/// Whether a child's log shows its work finished, which its summary can't
/// say: the main agent closes (kills) most children once they report, and a
/// cancelled turn leaves its children idle, not killed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Progress {
	/// Nothing from the model since the last message to the child.
	#[default]
	Started,
	/// A reply cut off, or the results up to this step index still owed.
	Open(u64),
	/// A finished reply, or the completed results of every tool it asked for.
	Finished,
}

impl Progress {
	/// Takes in the next record of the child's log.
	pub fn see(&mut self, step: &Step) {
		match step {
			Step::PlannerResponse { step_index, status, tool_calls, .. } => {
				*self = match (status.as_str(), tool_calls.len() as u64) {
					("DONE", 0) => Self::Finished,
					("DONE", calls) => Self::Open(step_index.saturating_add(calls)),
					_ => Self::Open(u64::MAX),
				};
			},
			// A failed, refused (a refusal stops the child) or cancelled tool,
			// and a background command's result, which stays RUNNING, leave the
			// work to the next reply.
			Step::Generic { step_index, status, .. } => {
				if status != "DONE" {
					*self = Self::Open(u64::MAX);
				} else if matches!(*self, Self::Open(last) if *step_index >= last) {
					*self = Self::Finished;
				}
			},
			// A message to the child (its task, the main agent's follow-up, a
			// background command's result) starts another turn. agy never ends
			// a child's log with one.
			Step::SystemMessage { .. } => *self = Self::Started,
			Step::ErrorMessage { .. } | Step::Ignored => {},
		}
	}
}

/// A tool requested in a planner response, in result order.
#[derive(Debug, Deserialize)]
pub struct Call {
	name: String,
	#[serde(default, deserialize_with = "arguments")]
	args: Map<String, Value>,
}

fn timestamp<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
	let at = String::deserialize(d)?
		.parse::<Timestamp>()
		.map_err(D::Error::custom)?;
	u64::try_from(at.as_millisecond()).map_err(D::Error::custom)
}

/// The argument object is JSON, but each field is itself encoded as JSON.
fn arguments<'de, D: Deserializer<'de>>(d: D) -> Result<Map<String, Value>, D::Error> {
	let mut args = Map::deserialize(d)?;
	for value in args.values_mut() {
		if let Value::String(s) = value
			&& let Ok(decoded) = serde_json::from_str(s)
		{
			*value = decoded;
		}
	}
	Ok(args)
}

fn error_text(error: Option<Value>) -> Option<String> {
	let text = match error? {
		Value::Object(mut obj) => obj.remove("message")?,
		value => value,
	};
	if let Value::String(text) = text {
		Some(text)
	} else {
		None
	}
}

/// A background command's GENERIC record never changes from RUNNING.
/// Only its own task sender can finish it; ordinary messages stay private.
fn task_result<'a>(content: &'a str, child: &str) -> Option<(u64, ToolStatus, &'a str)> {
	let message = content
		.lines()
		.find(|line| line.starts_with("[Message] "))?;
	let sender = message
		.split_once(" sender=")?
		.1
		.split_ascii_whitespace()
		.next()?;
	let index = sender
		.strip_prefix(child)?
		.strip_prefix("/task-")?
		.parse()
		.ok()?;
	let (_, body) = content.split_once(" content=Task id \"")?;
	let result = body.strip_prefix(sender)?.strip_prefix("\" ")?;
	let (outcome, output) = result.split_once(" with result:")?;
	let output = output.split("</SYSTEM_MESSAGE>").next()?.trim();
	let status = match outcome {
		"was canceled" => ToolStatus::Cancelled,
		"finished" => {
			let code = output
				.lines()
				.find_map(|s| s.strip_prefix("Command exited with code "))?;
			if code.trim_end_matches('.') == "0" {
				ToolStatus::Done
			} else {
				ToolStatus::Error
			}
		},
		_ => return None,
	};
	Some((index, status, output))
}

impl Transcript {
	/// Append one observed step to this child's read-only transcript.
	pub(crate) fn apply_step(&mut self, step: Step, parent: &str, child: &str) {
		match step {
			Step::PlannerResponse { step_index, created_at, content, tool_calls, .. } => {
				let text = content.filter(|s| !s.trim().is_empty());
				if text.is_none() && tool_calls.is_empty() {
					return;
				}
				// No submission, live turn or synthetic duration for a log
				// projection.
				let turn = if matches!(self.items().last().map(|i| &i.entry), Some(Entry::Turn(_))) {
					self.items().len() - 1
				} else {
					self.push(Entry::Turn(Box::new(Turn::new(TurnStatus::Done, created_at))))
				};
				if let Some(text) = text {
					self.agy_text(turn, text, false);
				}
				// GENERIC results occupy the next K indices, in call order.
				for (offset, Call { name, mut args }) in tool_calls.into_iter().enumerate() {
					let Some(index) = step_index.checked_add(offset as u64 + 1) else {
						break;
					};
					let mut tool = Tool::new(format!("agy:{index}"), created_at);
					let message = if name == "send_message"
						&& args.get("Recipient").and_then(Value::as_str) == Some(parent)
						&& args.get("Message").is_some_and(Value::is_string)
					{
						args.remove("Message")
					} else {
						None
					};
					tool.title.clone_from(&name);
					tool.given = Some(name);
					tool.raw_input = Some(Value::Object(args));
					tool.status = ToolStatus::Running;
					tool.resolve();
					self.place(tool, None, created_at);
					if let Some(Value::String(text)) = message {
						self.agy_text(turn, text, true);
					}
				}
			},
			Step::Generic { step_index, status, content, error } => {
				self.with_tool(&format!("agy:{step_index}"), |tool| {
					tool.status = match status.as_str() {
						"DONE" => ToolStatus::Done,
						"RUNNING" => ToolStatus::Running,
						"ERROR" => ToolStatus::Error,
						_ => return,
					};
					let error = error_text(error).filter(|s| content.as_ref() != Some(s));
					if content.is_some() || error.is_some() {
						tool.content.clear();
						for text in content.into_iter().chain(error) {
							tool
								.content
								.push(acp::ContentBlock::Text(acp::TextContent::new(text)).into());
						}
					}
				});
			},
			Step::ErrorMessage { content, error } => {
				if let Some(text) = content
					.filter(|s| !s.trim().is_empty())
					.or_else(|| error_text(error))
				{
					self.notice(Tone::Error, text);
				}
			},
			Step::SystemMessage { content: Some(text) } => {
				if let Some((index, status, output)) = task_result(&text, child) {
					self.with_tool(&format!("agy:{index}"), |tool| {
						if tool.name == "bash" && tool.status == ToolStatus::Running {
							tool.status = status;
							tool.content.clear();
							tool
								.content
								.push(acp::ContentBlock::Text(acp::TextContent::new(output)).into());
						}
					});
				}
			},
			Step::SystemMessage { content: None } | Step::Ignored => {},
		}
	}

	/// A report can also be the planner's visible response on either side
	/// of the send. Keep the delivery status, but show the prose only once.
	fn agy_text(&mut self, index: usize, text: String, report: bool) {
		self.update(index, |entry| {
			let Entry::Turn(turn) = entry else { return };
			let mut blocks = turn.blocks.iter().rev();
			let previous = if report {
				blocks.find(|b| matches!(b, Block::Text(..)))
			} else {
				blocks.next()
			};
			if !text.trim().is_empty()
				&& !matches!(previous, Some(Block::Text(last, _)) if last.trim() == text.trim())
			{
				turn.blocks.push(Block::Text(text, None));
			}
		});
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	fn apply(t: &mut Transcript, step: Value) {
		t.apply_step(serde_json::from_value(step).expect("compact step"), "parent", "child");
	}

	#[test]
	fn parallel_results_land_on_their_own_tools_without_synthetic_durations() {
		let mut t = Transcript::new();
		apply(
			&mut t,
			json!({
				"type":"PLANNER_RESPONSE", "step_index":4, "created_at":"2026-01-01T00:00:00Z",
				"content":"Checking both.", "tool_calls":[
					{"name":"read_file", "args":{"Path":"\"src/lib.rs\"", "StartLine":"12"}},
					{"name":"run_command", "args":{"CommandLine":"\"cargo check\""}}
				]
			}),
		);
		apply(&mut t, json!({"type":"GENERIC", "step_index":6, "status":"RUNNING"}));
		apply(
			&mut t,
			json!({"type":"GENERIC", "step_index":5, "status":"DONE", "content":"12: fn f() {}"}),
		);
		let read = t.tool("agy:5").expect("read");
		assert_eq!(read.name, "read");
		assert_eq!(read.raw_input, Some(json!({"Path":"src/lib.rs", "StartLine":12})));
		assert_eq!(
			(read.started, read.status, read.took),
			(1_767_225_600_000, ToolStatus::Done, None)
		);
		assert!(matches!(&read.content[..], [acp::ToolCallContent::Content(c)]
			if matches!(&c.content, acp::ContentBlock::Text(t) if t.text == "12: fn f() {}")));
		assert_eq!(t.tool("agy:6").expect("command").status, ToolStatus::Running);
		apply(
			&mut t,
			json!({"type":"GENERIC", "step_index":6, "status":"ERROR", "error":{"message":"failed"}}),
		);
		let command = t.tool("agy:6").expect("command");
		assert_eq!(command.status, ToolStatus::Error);
		assert!(matches!(&command.content[..], [acp::ToolCallContent::Content(c)]
			if matches!(&c.content, acp::ContentBlock::Text(t) if t.text == "failed")));
	}

	#[test]
	fn only_the_childs_own_background_command_can_report_its_exit() {
		let mut t = Transcript::new();
		apply(
			&mut t,
			json!({
				"type":"PLANNER_RESPONSE", "step_index":42, "created_at":"2026-01-01T00:00:00Z",
				"tool_calls":[{"name":"run_command","args":{"CommandLine":"\"cargo check\""}}]
			}),
		);
		apply(&mut t, json!({"type":"GENERIC","step_index":43,"status":"RUNNING"}));
		for (sender, expected) in [("other", ToolStatus::Running), ("child", ToolStatus::Error)] {
			let id = format!("{sender}/task-43");
			apply(
				&mut t,
				json!({
					"type": "SYSTEM_MESSAGE",
					"content": format!("<SYSTEM_MESSAGE>\n[Message] timestamp=now sender={id} priority=LOW content=Task id \"{id}\" finished with result:\nCommand exited with code 101.\nCommand output:\nfailed\n</SYSTEM_MESSAGE>")
				}),
			);
			assert_eq!(t.tool("agy:43").unwrap().status, expected);
		}
		assert!(t.last_assistant_text().is_none());
	}

	#[test]
	fn only_parent_reports_join_visible_prose_and_are_not_repeated() {
		let mut t = Transcript::new();
		for kind in ["USER_INPUT", "SYSTEM_MESSAGE", "CHECKPOINT"] {
			apply(&mut t, json!({"type":kind, "content":"injected"}));
		}
		apply(
			&mut t,
			json!({
				"type":"PLANNER_RESPONSE", "step_index":8, "created_at":"2026-01-01T00:00:00Z",
				"thinking":"hidden", "tool_calls":[
					{"name":"send_message", "args":{"Recipient":"\"peer\"", "Message":"\"question\""}},
					{"name":"send_message", "args":{"Recipient":"\"parent\"", "Message":"\"report\\nline 2\""}}
				]
			}),
		);
		assert_eq!(t.last_assistant_text().as_deref(), Some("report\nline 2"));
		apply(
			&mut t,
			json!({
				"type":"PLANNER_RESPONSE", "step_index":11, "created_at":"2026-01-01T00:00:01Z",
				"content":"report\nline 2"
			}),
		);
		assert_eq!(t.last_assistant_text().as_deref(), Some("report\nline 2"));
		assert_eq!(
			t.tool("agy:10").expect("delivery").raw_input,
			Some(json!({"Recipient":"parent"}))
		);
		let Some(Entry::Turn(turn)) = t.get(0) else {
			panic!("expected a turn")
		};
		assert!(matches!(&turn.blocks[..], [Block::Tool(_), Block::Tool(_), Block::Text(_, _)]));
	}
}
