@create $root_class named Familiar agent tools,agent_tools
@corify agent_tools as $agent_tools
@describe $agent_tools as Tools for LLM agents working through the Familiar client, served over MCP 2.1 (dns-com-familiar-agent) by the MCP feature in .dispatcher. To add a tool, add its spec to :specs() and a verb tool_<name>(args map), then run :announce_tools().
@property $agent_tools.allow_eval 0 r
@property $agent_tools.dispatcher #-1 r

@verb $agent_tools:mcp_message this none this rxd
@program $agent_tools:mcp_message
":mcp_message(who, name, values map) - a dns-com-familiar-agent message from who's client, passed on by the MCP feature (this.dispatcher).";
{who, name, vals} = args;
if (caller != this.dispatcher)
  return E_PERM;
endif
if (name == "dns-com-familiar-agent-list")
  this.dispatcher:send_to(who, "dns-com-familiar-agent-tools", [], ["tools" -> this:tools_for(who)]);
elseif (name == "dns-com-familiar-agent-call")
  id = `vals["id"] ! E_RANGE => ""';
  tool = `vals["tool"] ! E_RANGE => ""';
  "args* arrives as a list of pieces; joined with no separator, they're the arguments as JSON.";
  pieces = `vals["args"] ! E_RANGE => {}';
  json = typeof(pieces) == LIST ? tostr(@pieces) | tostr(pieces);
  "Tools can suspend (grep does), so each call runs in a task of its own, with the player's permissions.";
  fork (0)
    set_task_perms(who);
    try
      {ok, lines} = this:call(who, tool, json);
    except e (ANY)
      {ok, lines} = {0, {tostr("The tool failed: ", e[2])}};
    endtry
    this.dispatcher:send_to(who, "dns-com-familiar-agent-result", ["id" -> id, "ok" -> ok ? "1" | "0"], ["content" -> lines]);
  endfork
endif
return 1;
.

@verb $agent_tools:announce_tools this none this rxd
@program $agent_tools:announce_tools
":announce_tools([players]) => the players sent a fresh tool list. Run after changing :specs, :offers or allow_eval.";
"Default: every connected player. The dispatcher's :send_to skips anyone whose client didn't negotiate dns-com-familiar-agent.";
{?who = connected_players()} = args;
sent = {};
for p in (who)
  if (valid(p) && this.dispatcher:send_to(p, "dns-com-familiar-agent-tools", [], ["tools" -> this:tools_for(p)]))
    sent = {@sent, p};
  endif
endfor
return sent;
.

@verb $agent_tools:specs this none this rxd
@program $agent_tools:specs
"Each tool: its name, a description written for a model, and a JSON Schema for its arguments.";
"show is what the player's window shows of a call: \"none\", \"summary\" or \"full\". timeout is in seconds.";
obj = ["type" -> "string", "description" -> "An object: #123, $corified_name, me, here, or a name the player can match"];
verb = ["type" -> "string", "description" -> "A verb name (any of its aliases), or its 1-based index on the object"];
lines = ["type" -> "array", "items" -> ["type" -> "string"], "description" -> "The code, one string per line, without the final \".\""];
edit_item = ["type" -> "object", "properties" -> ["start_line" -> ["type" -> "integer"], "end_line" -> ["type" -> "integer"], "code" -> ["type" -> "array", "items" -> ["type" -> "string"]]], "required" -> {"start_line"}];
specs = {};
specs = {@specs, ["name" -> "list_verbs", "description" -> "Lists the verbs defined on an object: index, names, owner, permissions and argument specifiers. With inherited, also those on its ancestors, nearest first.", "input_schema" -> ["type" -> "object", "properties" -> ["obj" -> obj, "inherited" -> ["type" -> "boolean"]], "required" -> {"obj"}], "show" -> "none"]};
specs = {@specs, ["name" -> "list_verb", "description" -> "The code of a verb with 1-based line numbers, after a header line with where it is defined, its names, owner, permissions, arguments and line count. Inherited verbs are found on the ancestor that defines them. Optional start_line and end_line restrict the range returned.", "input_schema" -> ["type" -> "object", "properties" -> ["obj" -> obj, "verb" -> verb, "start_line" -> ["type" -> "integer", "description" -> "Optional 1-based first line to return"], "end_line" -> ["type" -> "integer", "description" -> "Optional 1-based last line to return (inclusive)"]], "required" -> {"obj", "verb"}], "show" -> "none"]};
specs = {@specs, ["name" -> "grep", "description" -> "Finds verbs whose code contains text, or matches a regular expression (MOO match() syntax, % escapes). Searches root and its descendants, or every object. Returns obj:verb, line number and the line.", "input_schema" -> ["type" -> "object", "properties" -> ["pattern" -> ["type" -> "string"], "regex" -> ["type" -> "boolean"], "root" -> obj, "limit" -> ["type" -> "integer", "description" -> "Most matches to return (default 200)"]], "required" -> {"pattern"}], "show" -> "summary", "timeout" -> 300]};
specs = {@specs, ["name" -> "find_verb", "description" -> "Finds objects that define a verb by name (like @vsearch). By default uses exact MOO verb-name matching (including aliases and * abbreviations); set substring or regex (MOO match() syntax, % escapes) to search verb name strings instead. Searches root and its descendants, or every object.", "input_schema" -> ["type" -> "object", "properties" -> ["name" -> ["type" -> "string", "description" -> "Verb name to find (or substring / regex pattern)"], "root" -> obj, "substring" -> ["type" -> "boolean", "description" -> "Match verb names containing name (case-insensitive substring)"], "regex" -> ["type" -> "boolean", "description" -> "Match verb names as a MOO regular expression (match() syntax, % escapes)"], "limit" -> ["type" -> "integer", "description" -> "Most matches to return (default 200)"]], "required" -> {"name"}], "show" -> "none", "timeout" -> 120]};
specs = {@specs, ["name" -> "add_verb", "description" -> "Adds a verb to an object, owned by the player. The verb is empty until program_verb sets its code.", "input_schema" -> ["type" -> "object", "properties" -> ["obj" -> obj, "names" -> ["type" -> "string", "description" -> "Space-separated names, e.g. \"l*ook examine\""], "perms" -> ["type" -> "string", "description" -> "Some of r, w, x, d (default rxd)"], "args" -> ["type" -> "string", "description" -> "dobj prep iobj, e.g. \"this none this\" (the default) or \"any at this\""]], "required" -> {"obj", "names"}]]};
specs = {@specs, ["name" -> "program_verb", "description" -> "Replaces a verb's code. Fails with the compiler's errors if it doesn't compile, leaving the old code in place.", "input_schema" -> ["type" -> "object", "properties" -> ["obj" -> obj, "verb" -> verb, "code" -> lines], "required" -> {"obj", "verb", "code"}]]};
specs = {@specs, ["name" -> "edit_verb", "description" -> "Edits a verb by 1-based line range (prefer this over program_verb for small changes). Either pass start_line (with optional end_line and code) for one edit, or edits (an array of {start_line, end_line, code} objects with line numbers from before any edits) to apply multiple non-overlapping edits atomically in one compile. Replaces start_line..end_line inclusive with code (omit code or pass [] to delete). Set end_line to start_line - 1 to insert before start_line without deleting (or start_line = length + 1 to append). Fails with compiler errors leaving the old code in place.", "input_schema" -> ["type" -> "object", "properties" -> ["obj" -> obj, "verb" -> verb, "start_line" -> ["type" -> "integer", "description" -> "1-based first line to replace (or line to insert before when end_line = start_line - 1, or length + 1 to append)"], "end_line" -> ["type" -> "integer", "description" -> "1-based last line to replace inclusive (default: start_line, or length when appending; set to start_line - 1 to insert without deleting)"], "code" -> ["type" -> "array", "items" -> ["type" -> "string"], "description" -> "Replacement lines (omit or [] to delete the range)"], "edits" -> ["type" -> "array", "items" -> edit_item, "description" -> "Multiple non-overlapping edits applied atomically (line numbers refer to the verb before edits)"]], "required" -> {"obj", "verb"}]]};
specs = {@specs, ["name" -> "delete_verb", "description" -> "Deletes a verb from an object.", "input_schema" -> ["type" -> "object", "properties" -> ["obj" -> obj, "verb" -> verb], "required" -> {"obj", "verb"}], "show" -> "full"]};
specs = {@specs, ["name" -> "set_verb_info", "description" -> "Changes a verb's permissions (like @chmod), names or owner, and/or its argument specifiers. Leave out what shouldn't change.", "input_schema" -> ["type" -> "object", "properties" -> ["obj" -> obj, "verb" -> verb, "perms" -> ["type" -> "string"], "names" -> ["type" -> "string"], "owner" -> obj, "args" -> ["type" -> "string", "description" -> "dobj prep iobj"]], "required" -> {"obj", "verb"}]]};
specs = {@specs, ["name" -> "create", "description" -> "Creates an object as a child of parent, owned by the player, and names it. Returns its number.", "input_schema" -> ["type" -> "object", "properties" -> ["parent" -> obj, "name" -> ["type" -> "string"]], "required" -> {"parent", "name"}]]};
specs = {@specs, ["name" -> "chparent", "description" -> "Changes an object's parent.", "input_schema" -> ["type" -> "object", "properties" -> ["obj" -> obj, "parent" -> obj], "required" -> {"obj", "parent"}]]};
specs = {@specs, ["name" -> "move", "description" -> "Moves an object to dest (or \"#-1\" / \"$nothing\" for nowhere). By default calls obj:moveto(dest) so hooks and accept checks run; set force to true to call the MOO move() built-in directly (like @move!).", "input_schema" -> ["type" -> "object", "properties" -> ["obj" -> obj, "dest" -> ["type" -> "string", "description" -> "Destination object (#123, $corified_name, me, here, matched name), or \"#-1\" / \"$nothing\""], "force" -> ["type" -> "boolean", "description" -> "Call built-in move() directly instead of obj:moveto(dest)"]], "required" -> {"obj", "dest"}]]};
specs = {@specs, ["name" -> "recycle", "description" -> "Destroys an object. This cannot be undone.", "input_schema" -> ["type" -> "object", "properties" -> ["obj" -> obj], "required" -> {"obj"}], "show" -> "full"]};
specs = {@specs, ["name" -> "object_info", "description" -> "An object's name, parent, ancestors, owner, location, flags, children count, and the properties defined on it.", "input_schema" -> ["type" -> "object", "properties" -> ["obj" -> obj], "required" -> {"obj"}], "show" -> "none"]};
specs = {@specs, ["name" -> "contents", "description" -> "Lists the objects inside obj (its .contents), with parent and owner. Set recursive to true to include nested contents with indentation.", "input_schema" -> ["type" -> "object", "properties" -> ["obj" -> obj, "recursive" -> ["type" -> "boolean", "description" -> "Also list contents of contained objects (default false)"], "limit" -> ["type" -> "integer", "description" -> "Most items to return (default 200)"]], "required" -> {"obj"}], "show" -> "none"]};
specs = {@specs, ["name" -> "children", "description" -> "Lists direct children of obj (unlike match_descendants, includes all direct instances regardless of whether they define props/verbs). Supports pagination with limit and offset.", "input_schema" -> ["type" -> "object", "properties" -> ["obj" -> obj, "limit" -> ["type" -> "integer", "description" -> "Most children to return (default 200)"], "offset" -> ["type" -> "integer", "description" -> "0-based index into children(obj) to start from (default 0)"]], "required" -> {"obj"}], "show" -> "none"]};
specs = {@specs, ["name" -> "match_descendants", "description" -> "Finds descendants of root whose name or aliases contain pattern (case-insensitive), or match a regular expression (MOO match() syntax, % escapes). Leave pattern empty to list descendants. By default, only returns objects that define at least one property or verb of their own (has_props_or_verbs, default true). With has_children, matches objects that have children; when both has_props_or_verbs and has_children are true, either condition matches (OR). Set both to false to include all instances. With fertile, only returns fertile (.f) objects.", "input_schema" -> ["type" -> "object", "properties" -> ["root" -> obj, "pattern" -> ["type" -> "string", "description" -> "Substring (or regex) to match in each object's name or aliases; omit or empty for all descendants"], "regex" -> ["type" -> "boolean"], "fertile" -> ["type" -> "boolean", "description" -> "Only match fertile (.f) objects"], "has_props_or_verbs" -> ["type" -> "boolean", "description" -> "Match objects that define at least one property or verb of their own (default true; combines with has_children using OR)"], "has_children" -> ["type" -> "boolean", "description" -> "Match objects that have at least one child (default false; combines with has_props_or_verbs using OR)"], "limit" -> ["type" -> "integer", "description" -> "Most matches to return (default 200)"]], "required" -> {"root"}], "show" -> "none", "timeout" -> 120]};
specs = {@specs, ["name" -> "find_property", "description" -> "Finds objects that define a property by name (like @psearch), not objects that only inherit it. By default matches exact property names (case-insensitive); set substring or regex (MOO match() syntax, % escapes) to search property names instead. Searches root and its descendants, or every object.", "input_schema" -> ["type" -> "object", "properties" -> ["name" -> ["type" -> "string", "description" -> "Property name to find (or substring / regex pattern)"], "root" -> obj, "substring" -> ["type" -> "boolean", "description" -> "Match property names containing name (case-insensitive substring)"], "regex" -> ["type" -> "boolean", "description" -> "Match property names as a MOO regular expression (match() syntax, % escapes)"], "limit" -> ["type" -> "integer", "description" -> "Most matches to return (default 200)"]], "required" -> {"name"}], "show" -> "none", "timeout" -> 120]};
specs = {@specs, ["name" -> "get_property", "description" -> "A property's value, as a MOO literal, with its owner and permissions.", "input_schema" -> ["type" -> "object", "properties" -> ["obj" -> obj, "name" -> ["type" -> "string"]], "required" -> {"obj", "name"}], "show" -> "none"]};
specs = {@specs, ["name" -> "set_property", "description" -> "Sets a property to a value written as a MOO literal (e.g. \"hello\", 3, {#1, \"a\"}). With add, adds it to the object first, owned by the player, with perms (default rc).", "input_schema" -> ["type" -> "object", "properties" -> ["obj" -> obj, "name" -> ["type" -> "string"], "value" -> ["type" -> "string"], "add" -> ["type" -> "boolean"], "perms" -> ["type" -> "string"]], "required" -> {"obj", "name", "value"}]]};
specs = {@specs, ["name" -> "set_property_info", "description" -> "Changes a property's owner (like @chown), permissions (like @chmod, e.g. \"rc\", \"r\", \"rwc\"), and/or renames a property defined on obj. Leave out what shouldn't change.", "input_schema" -> ["type" -> "object", "properties" -> ["obj" -> obj, "name" -> ["type" -> "string"], "owner" -> obj, "perms" -> ["type" -> "string", "description" -> "Some of r, w, c (e.g. \"rc\")"], "rename" -> ["type" -> "string", "description" -> "New name for a property defined directly on obj"]], "required" -> {"obj", "name"}]]};
specs = {@specs, ["name" -> "clear_property", "description" -> "Clears an inherited property on obj so it inherits its parent's value again (like @clearproperty). Fails if the property is defined directly on obj.", "input_schema" -> ["type" -> "object", "properties" -> ["obj" -> obj, "name" -> ["type" -> "string"]], "required" -> {"obj", "name"}]]};
specs = {@specs, ["name" -> "delete_property", "description" -> "Deletes a property defined directly on obj (like @rmproperty). Fails if the property is only inherited.", "input_schema" -> ["type" -> "object", "properties" -> ["obj" -> obj, "name" -> ["type" -> "string"]], "required" -> {"obj", "name"}], "show" -> "full"]};
specs = {@specs, ["name" -> "list_tasks", "description" -> "Lists queued (forked/suspended) tasks visible to the player, with task ID, scheduled time, owner, defining verb, line number, and [this] if different. Optional filters narrow by owner, object (verb location or this), or verb name substring.", "input_schema" -> ["type" -> "object", "properties" -> ["owner" -> obj, "obj" -> obj, "verb" -> ["type" -> "string", "description" -> "Substring to match against verb name"], "limit" -> ["type" -> "integer", "description" -> "Most tasks to return (default 200)"]], "required" -> {}], "show" -> "none"]};
specs = {@specs, ["name" -> "kill_task", "description" -> "Kills a queued task by its integer task ID (from list_tasks).", "input_schema" -> ["type" -> "object", "properties" -> ["task_id" -> ["type" -> "integer", "description" -> "Integer task ID to kill"]], "required" -> {"task_id"}], "show" -> "full"]};
specs = {@specs, ["name" -> "eval", "description" -> "Runs MOO code as the player (like ;) and returns the value as a literal. Statements need an explicit return.", "input_schema" -> ["type" -> "object", "properties" -> ["code" -> ["type" -> "string"]], "required" -> {"code"}], "show" -> "full"]};
return specs;
.

@verb $agent_tools:tools_for this none this rxd
@program $agent_tools:tools_for
":tools_for(who) => the specs who may use, as JSON lines for dns-com-familiar-agent-tools.";
{who} = args;
lines = {};
for spec in (this:specs())
  if (this:offers(spec["name"], who))
    lines = {@lines, generate_json(spec)};
  endif
endfor
return lines;
.

@verb $agent_tools:offers this none this rxd
@program $agent_tools:offers
":offers(tool name, who) => whether who may call it.";
{name, who} = args;
if (name == "eval")
  return this.allow_eval && is_player(who) && who.programmer;
endif
return 1;
.

@verb $agent_tools:call this none this rxd
@program $agent_tools:call
":call(who, tool, args json) => {ok, lines}. Runs with the caller's permissions.";
{who, tool, json} = args;
set_task_perms(caller_perms());
known = 0;
for spec in (this:specs())
  if (spec["name"] == tool)
    known = 1;
    break;
  endif
endfor
if (!known || !this:offers(tool, who))
  return {0, {"There's no tool called " + tool}};
endif
try
  a = json ? parse_json(json) | [];
except e (ANY)
  return {0, {"The arguments aren't JSON: " + e[2]}};
endtry
if (typeof(a) != MAP)
  return {0, {"The arguments must be a JSON object"}};
endif
try
  result = this:("tool_" + tool)(a);
except e (ANY)
  "A tool can raise a list of strings as the error's value, for lines after the message. Builtin errors carry other values (E_PROPNF: {object, name}), which aren't lines.";
  more = length(e) >= 3 && typeof(e[3]) == LIST && this:all_strings(e[3]) ? e[3] | {};
  return {0, {tostr(e[2]), @more}};
endtry
if (typeof(result) == STR)
  return {1, {result}};
elseif (typeof(result) == LIST && this:all_strings(result))
  return {1, result};
endif
try
  return {1, {generate_json(result)}};
except (ANY)
  return {1, {toliteral(result)}};
endtry
.

@verb $agent_tools:all_strings this none this rxd
@program $agent_tools:all_strings
for x in (args[1])
  if (typeof(x) != STR)
    return 0;
  endif
endfor
return 1;
.

@verb $agent_tools:literal this none this rxd
@program $agent_tools:literal
":literal(text) => the value of a MOO literal, such as \"hello\", 3, #1 or {1, [\"a\" -> E_PERM]}.";
"The text is checked before it is evaluated, since evaluating is running code: outside its";
"strings it may hold only what literals are made of, which leaves no way to write a call or";
"an assignment.";
"A programmer's literal is evaluated as the programmer. A player who isn't one can't call";
"eval(), so theirs is evaluated as this verb's owner, which the check makes safe.";
{text} = args;
who = caller_perms();
if (!valid(who) || who.programmer)
  set_task_perms(who);
endif
if (typeof(text) != STR)
  raise(E_INVARG, "The value isn't a MOO literal");
endif
i = 1;
n = length(text);
in_string = 0;
while (i <= n)
  c = text[i];
  if (in_string)
    if (c == "\\")
      i = i + 1;
    elseif (c == "\"")
      in_string = 0;
    endif
  elseif (c == "\"")
    in_string = 1;
  elseif (c == "E" && i < n && text[i + 1] == "_")
    "An error value: E_PERM and the like.";
    i = i + 1;
    while (i < n && index("ABCDEFGHIJKLMNOPQRSTUVWXYZ", text[i + 1]))
      i = i + 1;
    endwhile
  elseif (!index("0123456789+-.eE#{}[],> ", c))
    raise(E_INVARG, "The value isn't a MOO literal: " + toliteral(c) + " can't be in one (outside a string)");
  endif
  i = i + 1;
endwhile
if (in_string)
  raise(E_INVARG, "The value isn't a MOO literal: a string in it is never closed");
endif
parsed = eval("return " + text + ";");
if (!parsed[1])
  raise(E_INVARG, "The value isn't a MOO literal", parsed[2]);
endif
return parsed[2];
.

@verb $agent_tools:arg this none this rxd
@program $agent_tools:arg
":arg(args map, key [, default]) => the argument, or default (raising E_ARGS when there's none).";
{a, key, ?default = E_NONE} = args;
if (maphaskey(a, key))
  return a[key];
elseif (default == E_NONE)
  raise(E_ARGS, "Missing argument: " + key);
endif
return default;
.

@verb $agent_tools:obj this none this rxd
@program $agent_tools:obj
":obj(text) => the object it names, for the player.";
{s} = args;
set_task_perms(caller_perms());
if (typeof(s) == OBJ)
  o = s;
elseif (typeof(s) != STR || !s)
  raise(E_INVARG, "Not an object: " + toliteral(s));
elseif (s[1] == "#")
  "toobj() of anything it can't read (\"#abc\") is #0, the system object.";
  if (!match(s, "^#-?[0-9]+$"))
    raise(E_INVARG, "Not an object number: " + toliteral(s));
  endif
  o = toobj(s);
elseif (s[1] == "$")
  o = #0;
  for name in ($string_utils:explode(s[2..$], "."))
    o = o.(name);
  endfor
elseif (s == "me")
  o = player;
elseif (s == "here")
  o = player.location;
else
  o = player:my_match_object(s);
endif
if (typeof(o) != OBJ || !valid(o))
  raise(E_INVARG, "No object " + toliteral(s));
endif
return o;
.

@verb $agent_tools:verb this none this rxd
@program $agent_tools:verb
":verb(o, text) => {where it's defined, the verb's name or index there}.";
{o, v} = args;
set_task_perms(caller_perms());
if (typeof(v) == STR && v && toint(v) > 0 && tostr(toint(v)) == v)
  v = toint(v);
endif
if (typeof(v) == INT)
  return {o, v};
endif
where = o;
while (valid(where))
  try
    verb_info(where, v);
    return {where, v};
  except (E_VERBNF)
  endtry
  where = parent(where);
endwhile
raise(E_VERBNF, "No verb " + toliteral(v) + " on " + tostr(o) + " or its ancestors");
.

@verb $agent_tools:describe_verb this none this rxd
@program $agent_tools:describe_verb
":describe_verb(o, verb) => a one-line summary.";
{o, v} = args;
set_task_perms(caller_perms());
{owner, perms, names} = verb_info(o, v);
{dobj, prep, iobj} = verb_args(o, v);
return tostr(o, ":\"", names, "\" owner ", owner, " perms ", perms, " args ", dobj, " ", prep, " ", iobj);
.

@verb $agent_tools:has_recycler this none this rxd
@program $agent_tools:has_recycler
":has_recycler(verb) => whether the core has $recycler with that verb.";
return "recycler" in properties(#0) && valid($recycler) && $object_utils:has_verb($recycler, args[1]);
.

@verb $agent_tools:pause this none this rxd
@program $agent_tools:pause
"Suspends briefly when the task is running out of ticks or seconds.";
if (ticks_left() < 10000 || seconds_left() < 2)
  suspend(0);
endif
.

@verb $agent_tools:tool_list_verbs this none this rxd
@program $agent_tools:tool_list_verbs
set_task_perms(caller_perms());
{a} = args;
o = this:obj(this:arg(a, "obj"));
places = this:arg(a, "inherited", 0) ? {o, @ancestors(o)} | {o};
lines = {};
for where in (places)
  for i in [1..length(verbs(where))]
    lines = {@lines, tostr(i, ". ", this:describe_verb(where, i))};
  endfor
endfor
return lines || {"No verbs"};
.

@verb $agent_tools:tool_list_verb this none this rxd
@program $agent_tools:tool_list_verb
set_task_perms(caller_perms());
{a} = args;
{where, v} = this:verb(this:obj(this:arg(a, "obj")), this:arg(a, "verb"));
code = verb_code(where, v, 0, 1);
total = length(code);
has_start = maphaskey(a, "start_line");
has_end = maphaskey(a, "end_line");
s = has_start ? a["start_line"] | 1;
e = has_end ? a["end_line"] | total;
if (typeof(s) != INT || s < 1)
  raise(E_INVARG, "start_line must be a positive integer");
endif
if (typeof(e) != INT || e < 0)
  raise(E_INVARG, "end_line must be a non-negative integer");
endif
if (total == 0)
  return {tostr(this:describe_verb(where, v), " (0 lines)")};
endif
if (s > total)
  raise(E_INVARG, tostr("start_line (", s, ") exceeds verb length (", total, " lines)"));
endif
if (e > total)
  e = total;
endif
if (e < s)
  raise(E_INVARG, tostr("end_line (", e, ") is before start_line (", s, ")"));
endif
hdr = has_start || has_end ? tostr(this:describe_verb(where, v), " (lines ", s, "-", e, " of ", total, ")") | tostr(this:describe_verb(where, v), " (", total, " lines)");
out = {hdr};
for i in [s..e]
  out = {@out, tostr(i, ": ", code[i])};
endfor
return out;
.

@verb $agent_tools:tool_grep this none this rxd
@program $agent_tools:tool_grep
set_task_perms(caller_perms());
{a} = args;
pattern = this:arg(a, "pattern");
regex = this:arg(a, "regex", 0);
limit = this:arg(a, "limit", 200);
"Every object, or root and its descendants.";
objects = maphaskey(a, "root") ? {this:obj(a["root"]), @descendants(this:obj(a["root"]))} | 0;
found = {};
for i in [1..objects ? length(objects) | toint(max_object()) + 1]
  o = objects ? objects[i] | toobj(i - 1);
  if (valid(o))
    for v in [1..length(verbs(o))]
      try
        code = verb_code(o, v, 0, 1);
      except (ANY)
        code = {};
      endtry
      for n in [1..length(code)]
        if (regex ? match(code[n], pattern) | index(code[n], pattern))
          found = {@found, tostr(o, ":", verb_info(o, v)[3], " line ", n, ": ", code[n])};
          if (length(found) >= limit)
            return {@found, tostr("(stopped at ", limit, " matches)")};
          endif
        endif
      endfor
      this:pause();
    endfor
  endif
  this:pause();
endfor
return found || {"No matches"};
.

@verb $agent_tools:tool_find_verb this none this rxd
@program $agent_tools:tool_find_verb
set_task_perms(caller_perms());
{a} = args;
name = this:arg(a, "name");
if (typeof(name) != STR || !name)
  raise(E_INVARG, "name must be a non-empty string");
endif
substring = this:arg(a, "substring", 0);
regex = this:arg(a, "regex", 0);
if (substring && regex)
  raise(E_INVARG, "Specify at most one of substring or regex");
endif
if (regex)
  match("", name);
endif
limit = this:arg(a, "limit", 200);
if (typeof(limit) != INT || limit < 1)
  raise(E_INVARG, "limit must be a positive integer");
endif
if (maphaskey(a, "root") && a["root"] != "")
  r = this:obj(a["root"]);
  objects = {r, @descendants(r)};
else
  objects = 0;
endif
found = {};
for i in [1..objects ? length(objects) | toint(max_object()) + 1]
  o = objects ? objects[i] | toobj(i - 1);
  if (valid(o))
    if (substring || regex)
      vs = `verbs(o) ! ANY => {}';
      for v in [1..length(vs)]
        if (regex ? match(vs[v], name) | index(vs[v], name))
          oname = `o.name ! ANY => ""';
          info = `verb_info(o, v) ! ANY => 0';
          vargs = info ? `verb_args(o, v) ! ANY => 0' | 0;
          if (info && vargs)
            found = {@found, tostr(o, ":\"", info[3], "\" (\"", oname, "\") owner ", info[1], " perms ", info[2], " args ", vargs[1], " ", vargs[2], " ", vargs[3])};
          else
            found = {@found, tostr(o, ":\"", vs[v], "\" (\"", oname, "\") (unreadable)")};
          endif
          if (length(found) >= limit)
            return {@found, tostr("(stopped at ", limit, " matches)")};
          endif
        endif
      endfor
    else
      info = `verb_info(o, name) ! ANY => 0';
      if (info)
        oname = `o.name ! ANY => ""';
        vargs = `verb_args(o, name) ! ANY => 0';
        if (vargs)
          found = {@found, tostr(o, ":\"", info[3], "\" (\"", oname, "\") owner ", info[1], " perms ", info[2], " args ", vargs[1], " ", vargs[2], " ", vargs[3])};
        else
          found = {@found, tostr(o, ":\"", info[3], "\" (\"", oname, "\") owner ", info[1], " perms ", info[2])};
        endif
        if (length(found) >= limit)
          return {@found, tostr("(stopped at ", limit, " matches)")};
        endif
      endif
    endif
  endif
  this:pause();
endfor
return found || {"No matches"};
.

@verb $agent_tools:tool_add_verb this none this rxd
@program $agent_tools:tool_add_verb
set_task_perms(caller_perms());
{a} = args;
o = this:obj(this:arg(a, "obj"));
names = this:arg(a, "names");
spec = $string_utils:explode(this:arg(a, "args", "this none this"));
if (length(spec) != 3)
  raise(E_INVARG, "args must be three words: dobj prep iobj");
endif
add_verb(o, {player, this:arg(a, "perms", "rxd"), names}, spec);
return tostr("Added ", o, ":\"", names, "\" (verb ", length(verbs(o)), ")");
.

@verb $agent_tools:tool_program_verb this none this rxd
@program $agent_tools:tool_program_verb
set_task_perms(caller_perms());
{a} = args;
o = this:obj(this:arg(a, "obj"));
v = this:arg(a, "verb");
if (typeof(v) == STR && toint(v) > 0 && tostr(toint(v)) == v)
  v = toint(v);
endif
code = this:arg(a, "code");
if (typeof(code) != LIST || !this:all_strings(code))
  raise(E_INVARG, "code must be a list of lines");
endif
errors = set_verb_code(o, v, code);
if (errors)
  raise(E_INVARG, tostr("Verb not programmed: ", length(errors), " error(s)"), errors);
endif
return tostr("Programmed ", o, ":", v, " (", length(code), " lines)");
.

@verb $agent_tools:tool_edit_verb this none this rxd
@program $agent_tools:tool_edit_verb
set_task_perms(caller_perms());
{a} = args;
o = this:obj(this:arg(a, "obj"));
v = this:arg(a, "verb");
if (typeof(v) == STR && v && toint(v) > 0 && tostr(toint(v)) == v)
  v = toint(v);
endif
old_code = verb_code(o, v, 0, 1);
n = length(old_code);
if (maphaskey(a, "edits"))
  if (maphaskey(a, "start_line") || maphaskey(a, "end_line") || maphaskey(a, "code"))
    raise(E_INVARG, "Specify either edits or start_line/end_line/code, not both");
  endif
  raw_edits = a["edits"];
  if (typeof(raw_edits) != LIST || !raw_edits)
    raise(E_INVARG, "edits must be a non-empty list");
  endif
elseif (maphaskey(a, "start_line"))
  raw_edits = {a};
else
  raise(E_ARGS, "Missing argument: start_line or edits");
endif
"Normalize and validate each edit into {start, end, lines}.";
edits = {};
for ed in (raw_edits)
  if (typeof(ed) != MAP)
    raise(E_INVARG, "Each edit must be an object");
  endif
  if (!maphaskey(ed, "start_line"))
    raise(E_ARGS, "Missing argument: start_line");
  endif
  s = ed["start_line"];
  if (typeof(s) != INT || s < 1 || s > n + 1)
    raise(E_INVARG, tostr("start_line (", s, ") out of range 1..", n + 1, " (verb has ", n, " lines)"));
  endif
  if (maphaskey(ed, "end_line"))
    e = ed["end_line"];
  else
    e = s == n + 1 ? n | s;
  endif
  if (typeof(e) != INT || e < s - 1 || e > n)
    raise(E_INVARG, tostr("end_line (", e, ") out of range ", s - 1, "..", n, " for start_line ", s));
  endif
  repl = maphaskey(ed, "code") ? ed["code"] | {};
  if (typeof(repl) != LIST || !this:all_strings(repl))
    raise(E_INVARG, "code must be a list of strings");
  endif
  edits = {@edits, {s, e, repl}};
endfor
"Insertion-sort edits ascending by {start, end}.";
sorted = {};
for ed in (edits)
  pos = length(sorted) + 1;
  for i in [1..length(sorted)]
    if (ed[1] < sorted[i][1] || (ed[1] == sorted[i][1] && ed[2] < sorted[i][2]))
      pos = i;
      break;
    endif
  endfor
  sorted = {@sorted[1..pos - 1], ed, @sorted[pos..$]};
endfor
"Reject overlapping edits.";
for i in [1..length(sorted) - 1]
  s1 = sorted[i][1];
  e1 = sorted[i][2];
  s2 = sorted[i + 1][1];
  e2 = sorted[i + 1][2];
  if ((e1 >= s1 && s2 <= e1) || (e1 < s1 && e2 < s2 && s1 == s2))
    raise(E_INVARG, tostr("Overlapping edits: ", s1, "..", e1, " and ", s2, "..", e2));
  endif
endfor
"Apply edits bottom-to-top so earlier line numbers stay valid.";
new_code = old_code;
for idx in [1..length(sorted)]
  {s, e, repl} = sorted[length(sorted) - idx + 1];
  new_code = {@new_code[1..s - 1], @repl, @new_code[e + 1..$]};
endfor
errors = set_verb_code(o, v, new_code);
if (typeof(errors) == ERR)
  raise(errors);
elseif (errors)
  raise(E_INVARG, tostr("Verb not programmed: ", length(errors), " error(s)"), errors);
endif
final_code = verb_code(o, v, 0, 1);
m = length(final_code);
out = {tostr("Edited ", o, ":", v, " (", n, " -> ", m, " lines)")};
if (m > 0)
  "Show numbered context around the edited span.";
  ctx = 2;
  delta = 0;
  shown_to = 0;
  for ed in (sorted)
    {s, e, repl} = ed;
    new_s = s + delta;
    new_e = new_s + length(repl) - 1;
    lo = max(1, min(m, new_s - ctx));
    hi = min(m, max(new_s, new_e) + ctx);
    if (lo <= shown_to)
      lo = shown_to + 1;
    elseif (shown_to > 0 && lo <= hi)
      out = {@out, "..."};
    endif
    for i in [lo..hi]
      out = {@out, tostr(i, ": ", final_code[i])};
    endfor
    shown_to = max(shown_to, hi);
    delta = delta + length(repl) - (e - s + 1);
  endfor
endif
return out;
.

@verb $agent_tools:tool_delete_verb this none this rxd
@program $agent_tools:tool_delete_verb
set_task_perms(caller_perms());
{a} = args;
o = this:obj(this:arg(a, "obj"));
v = this:arg(a, "verb");
summary = this:describe_verb(o, v);
delete_verb(o, v);
return "Deleted " + summary;
.

@verb $agent_tools:tool_set_verb_info this none this rxd
@program $agent_tools:tool_set_verb_info
set_task_perms(caller_perms());
{a} = args;
o = this:obj(this:arg(a, "obj"));
v = this:arg(a, "verb");
"Arguments first: once the names change, v may no longer find the verb.";
if (maphaskey(a, "args"))
  spec = $string_utils:explode(a["args"]);
  if (length(spec) != 3)
    raise(E_INVARG, "args must be three words: dobj prep iobj");
  endif
  set_verb_args(o, v, spec);
endif
{owner, perms, names} = verb_info(o, v);
if (maphaskey(a, "owner"))
  owner = this:obj(a["owner"]);
endif
perms = this:arg(a, "perms", perms);
summary = this:describe_verb(o, v);
if (maphaskey(a, "names"))
  names = a["names"];
  summary = tostr(summary, "; renamed \"", names, "\"");
endif
set_verb_info(o, v, {owner, perms, names});
return maphaskey(a, "names") ? summary | this:describe_verb(o, v);
.

@verb $agent_tools:tool_create this none this rxd
@program $agent_tools:tool_create
set_task_perms(caller_perms());
{a} = args;
parent = this:obj(this:arg(a, "parent"));
"Through $recycler where the core has one, so quota and reuse work as with @create.";
if (this:has_recycler("_create"))
  o = $recycler:_create(parent);
else
  o = create(parent);
endif
o.name = this:arg(a, "name");
return tostr("Created ", o, " (", o.name, "), a child of ", parent);
.

@verb $agent_tools:tool_chparent this none this rxd
@program $agent_tools:tool_chparent
set_task_perms(caller_perms());
{a} = args;
o = this:obj(this:arg(a, "obj"));
p = this:obj(this:arg(a, "parent"));
chparent(o, p);
return tostr(o, " is now a child of ", p);
.

@verb $agent_tools:tool_move this none this rxd
@program $agent_tools:tool_move
set_task_perms(caller_perms());
{a} = args;
o = this:obj(this:arg(a, "obj"));
raw_dest = this:arg(a, "dest");
if (raw_dest in {"#-1", "$nothing", "nothing"} || raw_dest == #-1)
  dest = #-1;
else
  dest = this:obj(raw_dest);
endif
force = this:arg(a, "force", 0);
old_loc = o.location;
if (old_loc == dest)
  where = valid(dest) ? tostr(dest, " \"", `dest.name ! ANY => ""', "\"") | "$nothing";
  return tostr(o, " is already in ", where);
endif
if (force)
  move(o, dest);
else
  o:moveto(dest);
endif
cur = o.location;
old_str = valid(old_loc) ? tostr(old_loc, " \"", `old_loc.name ! ANY => ""', "\"") | "$nothing";
dest_str = valid(dest) ? tostr(dest, " \"", `dest.name ! ANY => ""', "\"") | "$nothing";
cur_str = valid(cur) ? tostr(cur, " \"", `cur.name ! ANY => ""', "\"") | "$nothing";
if (cur == dest)
  return tostr("Moved ", o, " \"", `o.name ! ANY => ""', "\" from ", old_str, " to ", dest_str);
elseif (cur == old_loc)
  raise(E_NACC, tostr(o, " did not move to ", dest_str, " (stayed in ", old_str, "); pass force=true to call move() directly"));
else
  return tostr("Moved ", o, " from ", old_str, " (requested ", dest_str, ", deflected to ", cur_str, ")");
endif
.

@verb $agent_tools:tool_recycle this none this rxd
@program $agent_tools:tool_recycle
set_task_perms(caller_perms());
{a} = args;
o = this:obj(this:arg(a, "obj"));
name = tostr(o, " (", o.name, ")");
if (this:has_recycler("_recycle"))
  $recycler:_recycle(o);
else
  recycle(o);
endif
return "Recycled " + name;
.

@verb $agent_tools:tool_object_info this none this rxd
@program $agent_tools:tool_object_info
set_task_perms(caller_perms());
{a} = args;
o = this:obj(this:arg(a, "obj"));
flags = {};
for f in ({"player", "programmer", "wizard", "r", "w", "f"})
  if (f == "player" ? is_player(o) | o.(f))
    flags = {@flags, f};
  endif
endfor
props = {};
for p in (properties(o))
  {owner, perms} = property_info(o, p);
  props = {@props, tostr(p, " (owner ", owner, ", perms ", perms, ")")};
endfor
return {tostr(o, " \"", o.name, "\""), tostr("parent ", parent(o), "; ancestors ", toliteral(ancestors(o))), tostr("owner ", o.owner, "; location ", o.location, "; flags ", toliteral(flags), "; ", length(children(o)), " children, ", length(verbs(o)), " verbs"), "properties defined here:", @props};
.

@verb $agent_tools:tool_contents this none this rxd
@program $agent_tools:tool_contents
set_task_perms(caller_perms());
{a} = args;
o = this:obj(this:arg(a, "obj"));
recursive = this:arg(a, "recursive", 0);
limit = this:arg(a, "limit", 200);
if (typeof(limit) != INT || limit < 1)
  raise(E_INVARG, "limit must be a positive integer");
endif
items = o.contents;
if (!items)
  return {tostr(o, " \"", `o.name ! ANY => ""', "\" has no contents")};
endif
stack = {};
for i in [1..length(items)]
  stack = {@stack, {items[i], 0}};
endfor
out = {tostr(o, " \"", `o.name ! ANY => ""', "\" (", length(items), " direct ", length(items) == 1 ? "item" | "items", "):")};
count = 0;
seen = {o};
while (stack)
  {x, depth} = stack[1];
  stack = stack[2..$];
  if (valid(x) && !(x in seen))
    seen = {@seen, x};
    indent = depth ? $string_utils:space(depth * 2) | "";
    xname = `x.name ! ANY => ""';
    p = parent(x);
    pname = valid(p) ? `p.name ! ANY => ""' | "";
    sub = x.contents;
    details = tostr("parent ", p, pname ? tostr(" \"", pname, "\"") | "", ", owner ", x.owner);
    if (sub && !recursive)
      details = tostr(details, ", ", length(sub), " inside");
    endif
    out = {@out, tostr(indent, x, " \"", xname, "\" (", details, ")")};
    count = count + 1;
    if (count >= limit)
      return {@out, tostr("(stopped at ", limit, " items)")};
    endif
    if (recursive && sub)
      sub_stack = {};
      for c in (sub)
        sub_stack = {@sub_stack, {c, depth + 1}};
      endfor
      stack = {@sub_stack, @stack};
    endif
  endif
  this:pause();
endwhile
return out;
.

@verb $agent_tools:tool_children this none this rxd
@program $agent_tools:tool_children
set_task_perms(caller_perms());
{a} = args;
o = this:obj(this:arg(a, "obj"));
limit = this:arg(a, "limit", 200);
if (typeof(limit) != INT || limit < 1)
  raise(E_INVARG, "limit must be a positive integer");
endif
offset = this:arg(a, "offset", 0);
if (typeof(offset) != INT || offset < 0)
  raise(E_INVARG, "offset must be a non-negative integer");
endif
kids = children(o);
total = length(kids);
if (!total)
  return {tostr(o, " \"", `o.name ! ANY => ""', "\" has no children")};
endif
if (offset >= total)
  return {tostr(o, " \"", `o.name ! ANY => ""', "\": ", total, " direct children (offset ", offset, " is past the end)")};
endif
stop = min(total, offset + limit);
out = {tostr(o, " \"", `o.name ! ANY => ""', "\": ", total, " direct ", total == 1 ? "child" | "children", total > stop || offset > 0 ? tostr(" (showing ", offset + 1, "-", stop, ")") | "")};
for i in [offset + 1..stop]
  x = kids[i];
  if (valid(x))
    xname = `x.name ! ANY => ""';
    loc = x.location;
    where = valid(loc) ? tostr(loc, " \"", `loc.name ! ANY => ""', "\"") | tostr(loc);
    nkids = length(children(x));
    nprops = length(`properties(x) ! ANY => {}');
    nverbs = length(`verbs(x) ! ANY => {}');
    details = tostr("owner ", x.owner, ", location ", where);
    if (nkids)
      details = tostr(details, ", ", nkids, nkids == 1 ? " child" | " children");
    endif
    if (nprops)
      details = tostr(details, ", ", nprops, nprops == 1 ? " prop" | " props");
    endif
    if (nverbs)
      details = tostr(details, ", ", nverbs, nverbs == 1 ? " verb" | " verbs");
    endif
    out = {@out, tostr(x, " \"", xname, "\"", x.f ? " [f]" | "", " (", details, ")")};
  endif
  this:pause();
endfor
if (stop < total)
  out = {@out, tostr("(", total - stop, " more; pass offset=", stop, " to continue)")};
endif
return out;
.

@verb $agent_tools:tool_match_descendants this none this rxd
@program $agent_tools:tool_match_descendants
set_task_perms(caller_perms());
{a} = args;
root = this:obj(this:arg(a, "root"));
pattern = this:arg(a, "pattern", "");
if (typeof(pattern) != STR)
  raise(E_INVARG, "pattern must be a string");
endif
regex = this:arg(a, "regex", 0);
fertile = this:arg(a, "fertile", 0);
has_props_or_verbs = this:arg(a, "has_props_or_verbs", 1);
has_children = this:arg(a, "has_children", 0);
limit = this:arg(a, "limit", 200);
if (typeof(limit) != INT || limit < 1)
  raise(E_INVARG, "limit must be a positive integer");
endif
found = {};
for x in (descendants(root))
  if (valid(x) && (!fertile || x.f))
    name = `x.name ! ANY => ""';
    aliases = `x.aliases ! ANY => {}';
    matched = !pattern;
    if (!matched)
      names = {name};
      if (typeof(aliases) == LIST)
        for alias in (aliases)
          if (typeof(alias) == STR)
            names = {@names, alias};
          endif
        endfor
      elseif (typeof(aliases) == STR)
        names = {@names, aliases};
      endif
      for s in (names)
        if (regex ? match(s, pattern) | index(s, pattern))
          matched = 1;
          break;
        endif
      endfor
    endif
    if (matched)
      nprops = length(`properties(x) ! ANY => {}');
      nverbs = length(`verbs(x) ! ANY => {}');
      nchildren = length(children(x));
      if ((!has_props_or_verbs && !has_children) || (has_props_or_verbs && (nprops || nverbs)) || (has_children && nchildren))
        loc = x.location;
        where = valid(loc) ? tostr(loc, " \"", `loc.name ! ANY => ""', "\"") | tostr(loc);
        details = tostr("parent ", parent(x), ", location ", where);
        if (nchildren)
          details = tostr(details, ", ", nchildren, nchildren == 1 ? " child" | " children");
        endif
        if (nprops)
          details = tostr(details, ", ", nprops, nprops == 1 ? " prop" | " props");
        endif
        if (nverbs)
          details = tostr(details, ", ", nverbs, nverbs == 1 ? " verb" | " verbs");
        endif
        if ((typeof(aliases) == LIST || typeof(aliases) == STR) && aliases)
          details = tostr(details, ", aliases ", toliteral(aliases));
        endif
        found = {@found, tostr(x, " \"", name, "\"", x.f ? " [f]" | "", " (", details, ")")};
        if (length(found) >= limit)
          return {@found, tostr("(stopped at ", limit, " matches)")};
        endif
      endif
    endif
  endif
  this:pause();
endfor
return found || {"No matches"};
.

@verb $agent_tools:tool_find_property this none this rxd
@program $agent_tools:tool_find_property
set_task_perms(caller_perms());
{a} = args;
name = this:arg(a, "name");
if (typeof(name) != STR || !name)
  raise(E_INVARG, "name must be a non-empty string");
endif
substring = this:arg(a, "substring", 0);
regex = this:arg(a, "regex", 0);
if (substring && regex)
  raise(E_INVARG, "Specify at most one of substring or regex");
endif
if (regex)
  match("", name);
endif
limit = this:arg(a, "limit", 200);
if (typeof(limit) != INT || limit < 1)
  raise(E_INVARG, "limit must be a positive integer");
endif
if (maphaskey(a, "root") && a["root"] != "")
  r = this:obj(a["root"]);
  objects = {r, @descendants(r)};
else
  objects = 0;
endif
found = {};
for i in [1..objects ? length(objects) | toint(max_object()) + 1]
  o = objects ? objects[i] | toobj(i - 1);
  if (valid(o))
    props = `properties(o) ! ANY => {}';
    if (props)
      if (substring || regex)
        for p in (props)
          if (regex ? match(p, name) | index(p, name))
            oname = `o.name ! ANY => ""';
            info = `property_info(o, p) ! ANY => 0';
            about = info ? tostr(" owner ", info[1], " perms ", info[2]) | " (unreadable)";
            found = {@found, tostr(o, ".", p, " (\"", oname, "\")", about)};
            if (length(found) >= limit)
              return {@found, tostr("(stopped at ", limit, " matches)")};
            endif
          endif
        endfor
      else
        idx = name in props;
        if (idx)
          p = props[idx];
          oname = `o.name ! ANY => ""';
          info = `property_info(o, p) ! ANY => 0';
          about = info ? tostr(" owner ", info[1], " perms ", info[2]) | " (unreadable)";
          found = {@found, tostr(o, ".", p, " (\"", oname, "\")", about)};
          if (length(found) >= limit)
            return {@found, tostr("(stopped at ", limit, " matches)")};
          endif
        endif
      endif
    endif
  endif
  this:pause();
endfor
return found || {"No matches"};
.

@verb $agent_tools:tool_get_property this none this rxd
@program $agent_tools:tool_get_property
set_task_perms(caller_perms());
{a} = args;
o = this:obj(this:arg(a, "obj"));
name = this:arg(a, "name");
value = o.(name);
try
  {owner, perms} = property_info(o, name);
  about = tostr("owner ", owner, ", perms ", perms);
except (E_PROPNF)
  about = "a built-in property";
endtry
return {about, toliteral(value)};
.

@verb $agent_tools:tool_set_property this none this rxd
@program $agent_tools:tool_set_property
set_task_perms(caller_perms());
{a} = args;
o = this:obj(this:arg(a, "obj"));
name = this:arg(a, "name");
value = this:literal(this:arg(a, "value"));
if (this:arg(a, "add", 0))
  add_property(o, name, value, {player, this:arg(a, "perms", "rc")});
else
  o.(name) = value;
endif
return tostr(o, ".", name, " = ", toliteral(value));
.

@verb $agent_tools:tool_set_property_info this none this rxd
@program $agent_tools:tool_set_property_info
set_task_perms(caller_perms());
{a} = args;
o = this:obj(this:arg(a, "obj"));
name = this:arg(a, "name");
if (typeof(name) != STR || !name)
  raise(E_INVARG, "name must be a non-empty string");
endif
has_owner = maphaskey(a, "owner");
has_perms = maphaskey(a, "perms");
has_rename = maphaskey(a, "rename");
if (!has_owner && !has_perms && !has_rename)
  raise(E_ARGS, "Specify at least one of owner, perms, or rename");
endif
info = property_info(o, name);
owner = has_owner ? this:obj(a["owner"]) | info[1];
perms = has_perms ? a["perms"] | info[2];
if (typeof(perms) != STR)
  raise(E_INVARG, "perms must be a string");
endif
rename = has_rename ? a["rename"] | 0;
if (has_rename && (typeof(rename) != STR || !rename))
  raise(E_INVARG, "rename must be a non-empty string");
endif
new_info = has_rename ? {owner, perms, rename} | {owner, perms};
set_property_info(o, name, new_info);
final_name = has_rename ? rename | name;
{cur_owner, cur_perms} = property_info(o, final_name);
if (has_rename)
  return tostr(o, ".", name, " renamed to .", final_name, " (owner ", cur_owner, ", perms ", cur_perms, ")");
endif
return tostr(o, ".", final_name, " (owner ", cur_owner, ", perms ", cur_perms, ")");
.

@verb $agent_tools:tool_clear_property this none this rxd
@program $agent_tools:tool_clear_property
set_task_perms(caller_perms());
{a} = args;
o = this:obj(this:arg(a, "obj"));
name = this:arg(a, "name");
if (typeof(name) != STR || !name)
  raise(E_INVARG, "name must be a non-empty string");
endif
try
  clear_property(o, name);
except (E_INVARG)
  raise(E_INVARG, tostr("Cannot clear ", o, ".", name, " (defined on ", o, "; use delete_property to remove it)"));
endtry
val = `tostr(" (now ", toliteral(o.(name)), ")") ! E_PERM => ""';
return tostr("Cleared ", o, ".", name, val);
.

@verb $agent_tools:tool_delete_property this none this rxd
@program $agent_tools:tool_delete_property
set_task_perms(caller_perms());
{a} = args;
o = this:obj(this:arg(a, "obj"));
name = this:arg(a, "name");
if (typeof(name) != STR || !name)
  raise(E_INVARG, "name must be a non-empty string");
endif
delete_property(o, name);
return tostr("Deleted ", o, ".", name);
.

@verb $agent_tools:tool_list_tasks this none this rxd
@program $agent_tools:tool_list_tasks
set_task_perms(caller_perms());
{a} = args;
owner_filter = maphaskey(a, "owner") && a["owner"] != "" ? this:obj(a["owner"]) | #-1;
obj_filter = maphaskey(a, "obj") && a["obj"] != "" ? this:obj(a["obj"]) | #-1;
verb_filter = this:arg(a, "verb", "");
if (typeof(verb_filter) != STR)
  raise(E_INVARG, "verb must be a string");
endif
limit = this:arg(a, "limit", 200);
if (typeof(limit) != INT || limit < 1)
  raise(E_INVARG, "limit must be a positive integer");
endif
tasks = queued_tasks();
now = time();
out = {};
for t in (tasks)
  q_id = t[1];
  start = t[2];
  owner = t[5];
  vloc = t[6];
  vname = t[7];
  lineno = t[8];
  tobj = t[9];
  if (owner_filter != #-1 && owner != owner_filter)
    continue;
  endif
  if (obj_filter != #-1 && vloc != obj_filter && tobj != obj_filter)
    continue;
  endif
  if (verb_filter && !index(vname, verb_filter))
    continue;
  endif
  if (start == -1)
    when = "reading input";
  elseif (start >= now)
    when = tostr("in ", start - now, "s (", ctime(start)[5..24], ")");
  else
    when = tostr(now - start, "s ago");
  endif
  oname = valid(owner) ? `owner.name ! ANY => ""' | "invalid";
  out = {@out, tostr(q_id, "  ", when, "  owner ", owner, oname ? tostr(" \"", oname, "\"") | "", "  ", vloc, ":\"", vname, "\" line ", lineno, tobj != vloc ? tostr(" [this ", tobj, "]") | "")};
  if (length(out) >= limit)
    return {@out, tostr("(stopped at ", limit, " of ", length(tasks), " tasks)")};
  endif
endfor
return out || {owner_filter != #-1 || obj_filter != #-1 || verb_filter ? "No matching queued tasks" | "No queued tasks"};
.

@verb $agent_tools:tool_kill_task this none this rxd
@program $agent_tools:tool_kill_task
set_task_perms(caller_perms());
{a} = args;
tid = this:arg(a, "task_id");
if (typeof(tid) != INT)
  raise(E_INVARG, "task_id must be an integer");
endif
if (tid == task_id())
  raise(E_INVARG, "Cannot kill the current task");
endif
desc = "";
for t in (queued_tasks())
  if (t[1] == tid)
    desc = tostr(" (", t[6], ":\"", t[7], "\" line ", t[8], ", owner ", t[5], t[9] != t[6] ? tostr(", this ", t[9]) | "", ")");
    break;
  endif
endfor
kill_task(tid);
return tostr("Killed task ", tid, desc);
.

@verb $agent_tools:tool_eval this none this rxd
@program $agent_tools:tool_eval
set_task_perms(caller_perms());
{a} = args;
result = eval(this:arg(a, "code"));
if (!result[1])
  raise(E_INVARG, "It didn't compile", result[2]);
endif
return toliteral(result[2]);
.

;$agent_tools.dispatcher = FEATURE
;FEATURE:set_handler($agent_tools, {["package" -> "dns-com-familiar-agent", "min-version" -> "1.0", "max-version" -> "1.0"]})
