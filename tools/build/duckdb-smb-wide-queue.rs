
	#[test]
	fn duckdb_smb_wide_queue_trial() {
		use crate::sqlite::{
			Value,
			query::Query,
			run::{Outcome, Scope, Step},
		};
		let local_root = std::path::PathBuf::from(std::env::var_os("TERN_SMB_LOCAL").unwrap());
		let unc_root = std::path::PathBuf::from(std::env::var_os("TERN_SMB_UNC").unwrap());
		let dir = tempfile::tempdir_in(&local_root).unwrap();
		let path = dir.path().join("wide.parquet");
		let literal = path.to_string_lossy().replace('\\', "/").replace('\'', "''");
		let cols = (0..51).map(|k| format!("((i // {}) % 251)::INTEGER AS c{k}", k+1)).collect::<Vec<_>>().join(", ");
		let writer = ::duckdb::Connection::open_in_memory().unwrap();
		writer.execute_batch(&format!(
			"COPY (SELECT i, md5(i::VARCHAR) AS payload, {cols} FROM range(1300000) t(i)) TO '{literal}' (FORMAT PARQUET, COMPRESSION ZSTD)"
		)).unwrap();
		drop(writer);
		let bytes = std::fs::metadata(&path).unwrap().len();
		eprintln!("WIDE_PROBE fixture_rows=1300000 fixture_cols=53 bytes={bytes}");
		let read_path = unc_root.join(dir.path().file_name().unwrap()).join("wide.parquet");
		let db = Db::spawn(Wake::Noop);
		let done = |label: &str, op| {
			let ticket = db.submit(op);
			let start = Instant::now();
			loop {
				if let Some(reply) = db.drain().into_iter().find_map(|(t, event)| match event {
					Event::Done(reply) if t == ticket => Some(*reply),
					_ => None,
				}) {
					eprintln!("WIDE_PROBE stage={label} ms={:.3}", start.elapsed().as_secs_f64()*1000.0);
					break reply;
				}
				assert!(start.elapsed() < Duration::from_secs(45), "WIDE_PROBE watchdog {label}");
				std::thread::sleep(Duration::from_millis(5));
			}
		};
		let Reply::Opened(Ok(opened)) = done("open", Op::Open {
			target: Target::File { path: read_path, read_only: true },
			options: OpenOptions::default(),
			quotes: Quotes::Double,
			project: None,
		}) else { panic!("open wide fixture"); };
		let relation = opened.schema.browsables().into_iter().next().unwrap();
		let q = Query::for_relation(relation.clone(), opened.schema.relation(&relation).unwrap());
		let page = |start| Op::Page {
			snapshot: None,
			model: 6,
			generation: 0,
			sql: q.select_sql(true),
			start,
			asked: 2000,
			lead: 1,
			encoding: None,
			thumbs: false,
			ahead: None,
		};
		assert!(matches!(done("initial_page", page(0)), Reply::Paged(Ok(_))));
		assert!(matches!(done("initial_count", Op::Count {
			snapshot: None, model: 6, generation: 0,
			sql: q.select_sql(true), count_sql: Some(q.count_sql()), whole: Some(relation),
		}), Reply::Counted(Ok(1_300_000))));
		let submitted = Instant::now();
		let mut page_tickets = std::collections::BTreeSet::new();
		for i in 1..=126 {
			page_tickets.insert(db.submit(page(i*2000)));
		}
		eprintln!("WIDE_PROBE pages_submitted={} submission_ms={:.3}", page_tickets.len(), submitted.elapsed().as_secs_f64()*1000.0);

		let run = db.submit(Op::RunStart { text: "SHOW TABLES;".into(), scope: Scope::All, at: 0..0 });
		let start = Instant::now();
		let mut page_done = 0;
		let mut stop_at = None;
		let mut cleanup_at = None;
		let fixed = std::env::var_os("WIDE_FIXED").is_some();
		let reply = loop {
			let mut found = None;
			for (t, event) in db.drain() {
				if let Event::Done(reply) = event {
					if page_tickets.remove(&t) { page_done += 1; }
					if t == run { found = Some(*reply); }
				}
			}
			if let Some(reply) = found { break reply; }
			if stop_at.is_none() && start.elapsed() >= Duration::from_secs(1) {
				if fixed { db.cancel(run); } else { db.interrupt(); }
				stop_at = Some(Instant::now());
				eprintln!("WIDE_PROBE Stop_requested elapsed_ms={:.3} pages_done={page_done}", start.elapsed().as_secs_f64()*1000.0);
			}
			if cleanup_at.is_none() && start.elapsed() >= Duration::from_secs(6) {
				db.stale(6, 1);
				cleanup_at = Some(Instant::now());
				eprintln!("WIDE_PROBE foreground_blocked_six_seconds pages_done={page_done}; diagnostic cleanup: invalidate Browse generation");
			}
			assert!(start.elapsed() < Duration::from_secs(45), "WIDE_PROBE foreground never responded; watchdog failure");
			std::thread::sleep(Duration::from_millis(5));
		};
		eprintln!("WIDE_PROBE foreground_result_ms={:.3} pages_done={page_done} stop_requested={} cleanup_required={} reply={reply:?}",
			start.elapsed().as_secs_f64()*1000.0, stop_at.is_some(), cleanup_at.is_some());
		if fixed && stop_at.is_none() {
			let Reply::Paused(p) = reply else { panic!("foreground reply missing"); };
			let Ok(Some(Step::Statement(s))) = p.step else { panic!("foreground statement missing"); };
			let Outcome::Snapshot { id, rows: 1, .. } = s.outcome else { panic!("foreground SHOW result missing"); };
			let Reply::Paged(Ok(result)) = done("show_page", Op::Page {
				snapshot: Some(id), model: 8, generation: 0, sql: "SHOW TABLES;".into(),
				start: 0, asked: 1, lead: 0, encoding: None, thumbs: false, ahead: None,
			}) else { panic!("SHOW result page missing"); };
			assert_eq!(result.rows, vec![vec![Value::Text("wide".into())]]);
		}
		// Drain only the obsolete test generation, not unrelated work.
		db.stale(6, 1);
		assert!(matches!(done("run_stop", Op::RunStop), Reply::Paused(_)));
		let Reply::Paused(p) = done("recovery", Op::RunStart {
			text: "SELECT 42;".into(), scope: Scope::All, at: 0..0,
		}) else { panic!("recovery reply missing"); };
		let Ok(Some(Step::Statement(s))) = p.step else { panic!("recovery statement missing"); };
		let Outcome::Snapshot { id, rows: 1, .. } = s.outcome else { panic!("recovery result missing"); };
		let Reply::Paged(Ok(result)) = done("recovery_page", Op::Page {
			snapshot: Some(id), model: 7, generation: 0, sql: "SELECT 42;".into(),
			start: 0, asked: 1, lead: 0, encoding: None, thumbs: false, ahead: None,
		}) else { panic!("recovery page missing"); };
		assert_eq!(result.rows, vec![vec![Value::Integer(42)]]);
	}
