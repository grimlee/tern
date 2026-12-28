local tern = require("tern")

tern.command({
	id = "show",
	title = "Show review notes",
	run = function(cx)
		-- The same scenario on main shows the review without the contribution.
		if cx.git.annotate then
			assert(cx.git:annotate("@focused", {
				notes = {
					{ id = "layout", path = "src/graph.rs", side = "new", to = 1,
						text = "Does this still hold for a merge?\nCheck the lane order with two parents.", tone = "warning" },
				},
				files = { ["src/graph.rs"] = { badge = "2" } },
			}))
		end
	end,
})

tern.command({
	id = "show-thread",
	title = "Show review thread",
	run = function(cx)
		assert(cx.git:annotate("@focused", {
			source = { kind = "worktree", side = "unstaged" },
			notes = {
				{ id = "layout", path = "src/graph.rs", side = "new", from = 1, to = 6,
					title = "omp - open", text = "Does this still hold for a merge?", tone = "warning" },
			},
		}))
	end,
})

tern.on("annotation", function(ev, cx)
	if ev.act == "click" and ev.id == "layout" and ev.path == "src/graph.rs" then
		assert(cx.git:annotate(ev.pane, {}))
		return true
	end
	return false
end)
