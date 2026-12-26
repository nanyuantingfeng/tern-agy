-- Host plugin for Tern: tracks active `agyx` shell panes and automatically
-- relaunches them with `--restore <sessionId>` when the Tern session daemon
-- restarts (crash, update, reboot) or reopens a closed tab.

local BOOT_AT = tern.now()
local BOOT_WINDOW_MS = 10000
local MAX_RECORD_AGE_MS = 7 * 24 * 60 * 60 * 1000 -- 7 days
local MAX_KV_ENTRIES = 128

local pending_restore = {}
local claimed_records = {}
local active_cache = nil

local function trim(s)
	if type(s) ~= "string" then
		return ""
	end
	return (string.gsub(s, "^%s*(.-)%s*$", "%1"))
end

local function normalize_path(path)
	if type(path) ~= "string" then
		return ""
	end
	local p = string.gsub(path, "\\", "/")
	if #p > 1 then
		p = string.gsub(p, "/+$", "")
	end
	return p
end

local function state_dir()
	local xdg = tern.getenv("XDG_STATE_HOME")
	if type(xdg) == "string" and #xdg > 0 and (string.sub(xdg, 1, 1) == "/" or string.match(xdg, "^%a:[/\\]")) then
		return normalize_path(xdg) .. "/agyx/pane-sessions"
	end
	local home = tern.getenv("HOME") or tern.getenv("USERPROFILE")
	if type(home) ~= "string" or home == "" then
		return nil
	end
	return normalize_path(home) .. "/.local/state/agyx/pane-sessions"
end

local function is_safe_pane_id(raw)
	if type(raw) ~= "string" or #raw == 0 or #raw > 64 then
		return false
	end
	return string.match(raw, "^[A-Za-z0-9_%-]+$") ~= nil
end

local function is_agyx_token(tok)
	if type(tok) ~= "string" or tok == "" then
		return false
	end
	local clean = string.gsub(tok, "^['\"]", "")
	clean = string.gsub(clean, "['\"]$", "")
	local base = string.match(clean, "([^/\\]+)$") or clean
	return base == "agyx" or base == "agyx.exe"
end

local function split_words(line)
	local words = {}
	local i = 1
	local n = #line
	while i <= n do
		while i <= n and string.match(string.sub(line, i, i), "%s") do
			i += 1
		end
		if i > n then
			break
		end
		local buf = {}
		local quote = nil
		while i <= n do
			local ch = string.sub(line, i, i)
			if quote then
				if ch == quote then
					quote = nil
				elseif ch == "\\" and quote == '"' and i < n then
					i += 1
					table.insert(buf, string.sub(line, i, i))
				else
					table.insert(buf, ch)
				end
			else
				if string.match(ch, "%s") then
					break
				elseif ch == "'" or ch == '"' then
					quote = ch
				elseif ch == "\\" and i < n then
					i += 1
					table.insert(buf, string.sub(line, i, i))
				else
					table.insert(buf, ch)
				end
			end
			i += 1
		end
		if #buf > 0 then
			table.insert(words, table.concat(buf))
		end
	end
	return words
end

-- Returns the invoked `agyx` executable token if `line` starts an interactive `agyx` session.
local function detect_agyx_program(line)
	if type(line) ~= "string" then
		return nil
	end
	local trimmed = trim(line)
	if trimmed == "" then
		return nil
	end
	local words = split_words(trimmed)
	local idx = 1
	while idx <= #words do
		local w = words[idx]
		if w == "TERN_TSP=0" then
			return nil
		end
		if string.match(w, "^[A-Za-z_][A-Za-z0-9_]*=") then
			idx += 1
		elseif w == "env" or w == "command" or w == "exec" or w == "time" or w == "nohup" then
			idx += 1
		elseif w == "--" then
			idx += 1
		else
			break
		end
	end
	local prog = words[idx]
	if not is_agyx_token(prog) then
		return nil
	end
	-- Ignore non-interactive submodes (`--help`, `--version`, `--doctor`).
	for j = idx + 1, #words do
		local arg = words[j]
		if arg == "--" then
			break
		end
		if arg == "-h" or arg == "--help" or arg == "-V" or arg == "--version" or arg == "--doctor" then
			return nil
		end
	end
	return prog
end

local function load_active_kv()
	if active_cache ~= nil then
		return active_cache
	end
	local ok, data = pcall(tern.kv.get, "active")
	if not ok or type(data) ~= "table" then
		active_cache = {}
	else
		active_cache = data
	end
	return active_cache
end

local function save_active_kv(map)
	-- Bound stored entries so kv.json never grows unboundedly.
	local now = tern.now()
	local entries = {}
	for k, v in pairs(map) do
		if type(v) == "table" and type(v.startedAt) == "number" then
			if now - v.startedAt <= 30 * 24 * 60 * 60 * 1000 then
				table.insert(entries, { key = k, ts = v.startedAt })
			else
				map[k] = nil
			end
		else
			map[k] = nil
		end
	end
	if #entries > MAX_KV_ENTRIES then
		table.sort(entries, function(a, b)
			return a.ts < b.ts
		end)
		for i = 1, #entries - MAX_KV_ENTRIES do
			map[entries[i].key] = nil
		end
	end
	active_cache = map
	pcall(tern.kv.set, "active", map)
end

local function read_pane_record(pane_str)
	if not is_safe_pane_id(pane_str) then
		return nil
	end
	local dir = state_dir()
	if not dir then
		return nil
	end
	local path = dir .. "/" .. pane_str .. ".json"
	local ok_read, raw = pcall(tern.fs.read, path)
	if not ok_read or type(raw) ~= "string" or raw == "" then
		return nil
	end
	local ok_dec, rec = pcall(tern.json.decode, raw)
	if not ok_dec or type(rec) ~= "table" then
		return nil
	end
	if type(rec.sessionId) ~= "string" or rec.sessionId == "" then
		return nil
	end
	return rec
end

local function is_restorable_record(rec, target_cwd, now)
	if type(rec) ~= "table" or rec.cleanExit ~= false then
		return false
	end
	if type(rec.sessionId) ~= "string" or rec.sessionId == "" then
		return false
	end
	if type(rec.updatedAtMs) == "number" and now - rec.updatedAtMs > MAX_RECORD_AGE_MS then
		return false
	end
	if type(target_cwd) == "string" and target_cwd ~= "" and type(rec.cwd) == "string" and rec.cwd ~= "" then
		if normalize_path(rec.cwd) ~= normalize_path(target_cwd) then
			return false
		end
	end
	return true
end

local function quote_arg(arg, shell_program)
	if string.match(arg, "^[A-Za-z0-9_./:@%+%-=]+$") then
		return arg
	end
	local base = string.lower(string.match(shell_program or "", "([^/\\]+)$") or "")
	if base == "fish" then
		local escaped = string.gsub(arg, "\\", "\\\\")
		escaped = string.gsub(escaped, "'", "\\'")
		return "'" .. escaped .. "'"
	elseif base == "pwsh" or base == "pwsh.exe" or base == "powershell" or base == "powershell.exe" then
		return "'" .. string.gsub(arg, "'", "''") .. "'"
	elseif base == "cmd" or base == "cmd.exe" then
		return '"' .. string.gsub(arg, '"', '""') .. '"'
	else
		return "'" .. string.gsub(arg, "'", "'\\''") .. "'"
	end
end

local function build_restore_command(program, rec, shell_program)
	local parts = { quote_arg(program or "agyx", shell_program) }
	if type(rec.restoreArgs) == "table" then
		for _, arg in ipairs(rec.restoreArgs) do
			if type(arg) == "string" and arg ~= "" then
				table.insert(parts, quote_arg(arg, shell_program))
			end
		end
	end
	table.insert(parts, "--restore")
	table.insert(parts, quote_arg(rec.sessionId, shell_program))
	return table.concat(parts, " ")
end

local function find_pane_info(pane_id)
	local ok, list = pcall(tern.pane.list)
	if not ok or type(list) ~= "table" then
		return nil
	end
	for _, info in ipairs(list) do
		if info.pane == pane_id then
			return info
		end
	end
	return nil
end

local function try_fire_restore(pane_id)
	local entry = pending_restore[pane_id]
	if not entry or entry.fired then
		return
	end
	if entry.timer then
		pcall(function()
			entry.timer:cancel()
		end)
		entry.timer = nil
	end
	local info = find_pane_info(pane_id)
	if not info then
		pending_restore[pane_id] = nil
		return
	end
	-- Never inject a command if the pane is already running something (e.g. agyx or user input).
	if info.busy or is_agyx_token(info.program) then
		pending_restore[pane_id] = nil
		return
	end
	entry.fired = true
	pending_restore[pane_id] = nil
	if entry.oldKvKey and entry.oldKvKey ~= tostring(pane_id) then
		local active = load_active_kv()
		active[entry.oldKvKey] = nil
		save_active_kv(active)
	end
	tern.pane.write(pane_id, entry.cmd .. "\r")
end

local function schedule_restore(pane_id, cmd, old_kv_key)
	pending_restore[pane_id] = {
		cmd = cmd,
		oldKvKey = old_kv_key,
		fired = false,
		timer = nil,
	}
	-- Fallback timer if the shell does not emit a fresh OSC 7 cwd event at startup.
	local ok, handle = pcall(tern.timer, 900, function()
		try_fire_restore(pane_id)
	end)
	if ok and pending_restore[pane_id] then
		pending_restore[pane_id].timer = handle
	end
end

tern.on("command_started", function(ev, _cx)
	if type(ev) ~= "table" or type(ev.pane) ~= "number" then
		return
	end
	-- Cancel any pending restore if the user or shell already started a command.
	if pending_restore[ev.pane] then
		local pending = pending_restore[ev.pane]
		if pending.timer then
			pcall(function()
				pending.timer:cancel()
			end)
		end
		pending_restore[ev.pane] = nil
	end
	local prog = detect_agyx_program(ev.line)
	if not prog then
		return
	end
	local active = load_active_kv()
	active[tostring(ev.pane)] = {
		program = prog,
		cwd = ev.cwd,
		startedAt = tern.now(),
	}
	save_active_kv(active)
end)

tern.on("command_finished", function(ev, _cx)
	if type(ev) ~= "table" or type(ev.pane) ~= "number" then
		return
	end
	local key = tostring(ev.pane)
	local active = load_active_kv()
	if active[key] ~= nil then
		active[key] = nil
		save_active_kv(active)
	end
end)

tern.on("pane_exited", function(ev, _cx)
	if type(ev) ~= "table" or type(ev.pane) ~= "number" then
		return
	end
	if pending_restore[ev.pane] then
		local pending = pending_restore[ev.pane]
		if pending.timer then
			pcall(function()
				pending.timer:cancel()
			end)
		end
		pending_restore[ev.pane] = nil
	end
	local key = tostring(ev.pane)
	local active = load_active_kv()
	if active[key] ~= nil then
		active[key] = nil
		save_active_kv(active)
	end
end)

tern.on("cwd", function(ev, _cx)
	if type(ev) ~= "table" or type(ev.pane) ~= "number" then
		return
	end
	local entry = pending_restore[ev.pane]
	if not entry or entry.fired or entry.cwdSeen then
		return
	end
	entry.cwdSeen = true
	if entry.timer then
		pcall(function()
			entry.timer:cancel()
		end)
		entry.timer = nil
	end
	-- Wait briefly for the shell's first prompt to settle before writing.
	local ok, handle = pcall(tern.timer, 150, function()
		try_fire_restore(ev.pane)
	end)
	if ok and pending_restore[ev.pane] then
		pending_restore[ev.pane].timer = handle
	end
end)

tern.on("spawn", function(spec)
	if type(spec) ~= "table" or type(spec.env) ~= "table" then
		return nil
	end
	-- If Tern is already spawning `agyx` directly (e.g. Agent Block), agyx itself auto-restores.
	if is_agyx_token(spec.program) then
		return nil
	end
	if type(spec.args) == "table" then
		for _, a in ipairs(spec.args) do
			if type(a) == "string" and detect_agyx_program(a) then
				return nil
			end
		end
	end

	local pane_str = spec.env.TERN_PANE
	local pane_id = tonumber(pane_str)
	if not pane_id or not is_safe_pane_id(pane_str) then
		return nil
	end

	local now = tern.now()
	local active = load_active_kv()

	-- 1. Exact TERN_PANE match (covers daemon restart preserving pane ID & Reopen closed tab).
	local exact_rec = read_pane_record(pane_str)
	if exact_rec and is_restorable_record(exact_rec, spec.cwd, now) and not claimed_records[exact_rec.sessionId] then
		claimed_records[exact_rec.sessionId] = true
		local kv_entry = active[pane_str]
		local program = (type(kv_entry) == "table" and kv_entry.program) or "agyx"
		local cmd = build_restore_command(program, exact_rec, spec.program)
		schedule_restore(pane_id, cmd, pane_str)
		return nil
	end

	-- 2. During the initial daemon boot restore window, fall back to an active `agyx` record
	--    matching the same cwd in case Tern assigned a new TERN_PANE ID on restart.
	if now - BOOT_AT <= BOOT_WINDOW_MS and type(spec.cwd) == "string" and spec.cwd ~= "" then
		local best_rec = nil
		local best_kv_key = nil
		local best_prog = nil
		for kv_key, kv_entry in pairs(active) do
			local rec = read_pane_record(kv_key)
			if rec and is_restorable_record(rec, spec.cwd, now) and not claimed_records[rec.sessionId] then
				if not best_rec or (rec.updatedAtMs or 0) > (best_rec.updatedAtMs or 0) then
					best_rec = rec
					best_kv_key = kv_key
					best_prog = (type(kv_entry) == "table" and kv_entry.program) or "agyx"
				end
			end
		end
		if best_rec then
			claimed_records[best_rec.sessionId] = true
			local cmd = build_restore_command(best_prog, best_rec, spec.program)
			schedule_restore(pane_id, cmd, best_kv_key)
		end
	end

	return nil
end)
