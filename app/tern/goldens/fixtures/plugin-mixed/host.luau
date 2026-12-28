local tern = require("tern")

tern.block.define("dash", {
	init = function() return { n = 0 } end,
	view = function(s) return { main = tern.ui.col({ tern.ui.text("Presses: " .. s.n) }) } end,
	key = function(s) s.n += 1 end,
})
