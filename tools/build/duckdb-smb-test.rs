
	#[test]
	fn duckdb_smb_trial() {
		use crate::sqlite::{
			Value,
			query::Query,
			run::{Outcome, Scope, Step},
		};

		let local_root = std::path::PathBuf::from(std::env::var_os("TERN_SMB_LOCAL").expect("synthetic local root"));
		let unc_root = std::path::PathBuf::from(std::env::var_os("TERN_SMB_UNC").expect("synthetic UNC root"));
		let mapped_root = std::path::PathBuf::from(std::env::var_os("TERN_SMB_MAPPED").expect("test mapped drive"));
		let dir = tempfile::tempdir_in(&local_root).unwrap();
		let path = dir.path().join("fixture.parquet");
		let literal = path.to_string_lossy().replace('\\', "/").replace('\'', "''");
		let writer = ::duckdb::Connection::open_in_memory().unwrap();
		writer
			.execute_batch(&format!(
				"COPY (SELECT i, md5(i::VARCHAR) AS payload FROM range(1000000) t(i)) \
				 TO '{literal}' (FORMAT PARQUET, COMPRESSION UNCOMPRESSED)"
			))
			.unwrap();
		drop(writer);
		let bytes = std::fs::metadata(&path).unwrap().len();
		assert!(bytes > 32 * 1024 * 1024, "fixture too small: {bytes}");

		let subdir = dir.path().file_name().unwrap();
		eprintln!("SMB_PROBE fixture_bytes={bytes}");
		for (route, read_path) in [
			("local", path.clone()),
			("unc", unc_root.join(subdir).join("fixture.parquet")),
			("mapped", mapped_root.join(subdir).join("fixture.parquet")),
			("mapped_repeat", mapped_root.join(subdir).join("fixture.parquet")),
			("unc_repeat", unc_root.join(subdir).join("fixture.parquet")),
			("local_repeat", path.clone()),
		] {
		let db = Db::spawn(Wake::Noop);
		let done = |stage: &str, op| {
			let ticket = db.submit(op);
			let start = Instant::now();
			loop {
				if let Some(reply) = db.drain().into_iter().find_map(|(t, ev)| match ev {
					Event::Done(reply) if t == ticket => Some(*reply),
					_ => None,
				}) {
					eprintln!("SMB_PROBE route={route} stage={stage} ms={:.3}", start.elapsed().as_secs_f64() * 1000.0);
					break reply;
				}
				assert!(
					start.elapsed() < Duration::from_secs(30),
					"SMB_PROBE {route} {stage}: worker ticket {ticket} did not finish"
				);
				std::thread::sleep(Duration::from_millis(2));
			}
		};
		let Reply::Opened(Ok(opened)) = done("open", Op::Open {
			target:  Target::File { path: read_path, read_only: true },
			options: OpenOptions::default(),
			quotes:  Quotes::Double,
			project: None,
		}) else {
			panic!("failed opening synthetic Parquet");
		};
		let relation = opened.schema.browsables().into_iter().next().unwrap();
		let q = Query::for_relation(relation.clone(), opened.schema.relation(&relation).unwrap());
		let execute = |sql: &str, model: u32, expected: Value| {
			let Reply::Paused(paused) =
				done(sql, Op::RunStart { text: sql.into(), scope: Scope::All, at: 0..0 })
			else {
				panic!("missing Execute reply: {sql}");
			};
			let Ok(Some(Step::Statement(statement))) = paused.step else {
				panic!("missing Execute statement: {sql}");
			};
			let Outcome::Snapshot { id, rows, .. } = statement.outcome else {
				panic!("Execute did not return snapshot: {sql}");
			};
			assert_eq!(rows, 1);
			let Reply::Paged(Ok(page)) = done("page", Op::Page {
				snapshot: Some(id),
				model,
				generation: 0,
				sql: sql.into(),
				start: 0,
				asked: 10,
				lead: 1,
				encoding: None,
				thumbs: false,
				ahead: None,
			}) else {
				panic!("missing Execute page: {sql}");
			};
			assert_eq!(page.rows, vec![vec![expected]]);
			assert!(matches!(
				done("continue", Op::RunContinue),
				Reply::Paused(p) if matches!(p.step, Ok(None))
			));
		};

		execute("SELECT 42;", 10, Value::Integer(42));
		execute("SHOW TABLES;", 11, Value::Text("fixture".into()));
		assert!(matches!(
			done("browse_page", Op::Page {
				snapshot: None,
				model: 12,
				generation: 0,
				sql: q.select_sql(true),
				start: 0,
				asked: 2000,
				lead: 1,
				encoding: None,
				thumbs: false,
				ahead: Some(28),
			}),
			Reply::Paged(Ok(_))
		));
		assert!(matches!(
			done("count", Op::Count {
				snapshot:   None,
				model:      12,
				generation: 0,
				sql:        q.select_sql(true),
				count_sql:  Some(q.count_sql()),
				whole:      Some(relation),
			}),
			Reply::Counted(Ok(1_000_000))
		));
		execute("SHOW TABLES;", 13, Value::Text("fixture".into()));
		execute("SELECT 42;", 14, Value::Integer(42));
		// Exercise the same worker interrupt entry point used by Stop. This is
		// a long CPU/reader query against the shared fixture, not an OS-level
		// hung SMB request or an actual GUI click.
		if route == "unc" {
			let slow = "SELECT count(*) FROM fixture f, range(1000000) r(j) WHERE sin(f.i * j) > 0.0".to_owned();
			let count_ticket = db.submit(Op::Count {
				snapshot: None,
				model: 99,
				generation: 0,
				sql: slow.clone(),
				count_sql: Some(slow),
				whole: None,
			});
			let start = Instant::now();
			while !db.shared.duck_active.lock().as_ref().is_some_and(|a| a.ticket == count_ticket) {
				assert!(start.elapsed() < Duration::from_secs(5), "SMB_PROBE slow Count never dispatched");
				std::thread::sleep(Duration::from_millis(2));
			}
			eprintln!("SMB_PROBE overlapping_count_dispatched_ms={:.3}", start.elapsed().as_secs_f64()*1000.0);
			let run_ticket = db.submit(Op::RunStart {
				text: "SHOW TABLES;".into(), scope: Scope::All, at: 0..0,
			});
			std::thread::sleep(Duration::from_millis(250));
			let start = Instant::now();
			db.interrupt();
			let mut count_done = false;
			let mut run_done = false;
			while !(count_done && run_done) {
				for (t, event) in db.drain() {
					if let Event::Done(reply) = event {
						if t == count_ticket { count_done = true; eprintln!("SMB_PROBE overlap_count_done_ms={:.3} reply={reply:?}", start.elapsed().as_secs_f64()*1000.0); }
						if t == run_ticket { run_done = true; eprintln!("SMB_PROBE overlap_execute_done_ms={:.3} reply={reply:?}", start.elapsed().as_secs_f64()*1000.0); }
					}
				}
				assert!(start.elapsed() < Duration::from_secs(15), "SMB_PROBE overlap Stop timeout");
				std::thread::sleep(Duration::from_millis(5));
			}
			assert!(matches!(done("overlap_stop", Op::RunStop), Reply::Paused(_)));
			execute("SELECT 42;", 16, Value::Integer(42));

			let ticket = db.submit(Op::RunStart {
				text: "SELECT sum(sin(f.i * j)) FROM fixture f, range(1000000) r(j);".into(),
				scope: Scope::All,
				at: 0..0,
			});
			std::thread::sleep(Duration::from_millis(250));
			let start = Instant::now();
			db.interrupt();
			let reply = loop {
				if let Some(reply) = db.drain().into_iter().find_map(|(t, ev)| match ev {
					Event::Done(reply) if t == ticket => Some(*reply),
					_ => None,
				}) {
					break reply;
				}
				assert!(start.elapsed() < Duration::from_secs(15), "SMB_PROBE Stop timeout");
				std::thread::sleep(Duration::from_millis(5));
			};
			eprintln!("SMB_PROBE route=unc stage=interrupt ms={:.3} reply={reply:?}", start.elapsed().as_secs_f64() * 1000.0);
			assert!(matches!(done("stop", Op::RunStop), Reply::Paused(_)));
			execute("SELECT 42;", 15, Value::Integer(42));
		}

		// Optional controlled disconnection, only the runner's unique test share.
		if route == "unc_repeat" && std::env::var_os("TERN_SMB_FAULT").is_some() {
			let share = std::env::var_os("TERN_SMB_SHARE").expect("fixture share name");
			let script = std::env::var_os("TERN_SMB_FAULT_SCRIPT").expect("fixture removal script");
			let output = std::process::Command::new("pwsh")
				.args(["-NoProfile", "-NonInteractive", "-File"])
				.arg(script).arg("-Name").arg(share)
				.arg("-ExpectedPath").arg(&local_root)
				.output().unwrap();
			eprintln!("SMB_PROBE fault_setup status={:?} stdout={} stderr={}",
				output.status.code(), String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
			assert!(output.status.success(), "failed to remove the isolated synthetic share");
			let ticket = db.submit(Op::RunStart {
				text: "SELECT sum(length(payload)) FROM fixture;".into(),
				scope: Scope::All,
				at: 0..0,
			});
			let start = Instant::now();
			let mut interrupted = false;
			let reply = loop {
				if let Some(reply) = db.drain().into_iter().find_map(|(t, ev)| match ev {
					Event::Done(reply) if t == ticket => Some(*reply),
					_ => None,
				}) { break reply; }
				if !interrupted && start.elapsed() >= Duration::from_millis(250) {
					db.interrupt();
					interrupted = true;
				}
				assert!(start.elapsed() < Duration::from_secs(20), "SMB_PROBE disconnected-share Stop timeout");
				std::thread::sleep(Duration::from_millis(5));
			};
			eprintln!("SMB_PROBE disconnected_share interrupted={interrupted} ms={:.3} reply={reply:?}", start.elapsed().as_secs_f64() * 1000.0);
			assert!(matches!(done("disconnected_stop", Op::RunStop), Reply::Paused(_)));
			let reply = done("disconnected_show_tables", Op::RunStart {
				text: "SHOW TABLES;".into(), scope: Scope::All, at: 0..0,
			});
			eprintln!("SMB_PROBE disconnected_show_tables reply={reply:?}");
			assert!(matches!(done("disconnected_final_stop", Op::RunStop), Reply::Paused(_)));
		}
		assert!(matches!(done("close", Op::Close), Reply::Landed(_)));
		}
	}
