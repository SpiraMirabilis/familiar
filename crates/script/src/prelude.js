// The scripting API, loaded into each session's JavaScript runtime before any user script.
// User scripts get `mu`, timers and `console`; the host drives everything through `__mu`.
// Native functions: __mu_post(kind, argsJson) queues an action, __mu_now() is milliseconds since
// the runtime started.
(() => {
  const nativePost = __mu_post;
  const nativeNow = __mu_now;
  const post = (kind, ...args) => nativePost(kind, JSON.stringify(args));
  const show = (value) => {
    if (typeof value === 'string') return value;
    if (value === undefined) return 'undefined';
    if (typeof value === 'function') return `[function ${value.name || 'anonymous'}]`;
    try {
      return JSON.stringify(value) ?? String(value);
    } catch {
      return String(value);
    }
  };
  const describe = (e) => (e && e.stack ? `${e.message}\n${e.stack}`.trimEnd() : String(e));
  const report = (where, e) => post('error', `${where}: ${describe(e)}`);

  // Event names are case-insensitive, so "gmcp:Char.Vitals" and "gmcp:char.vitals" match.
  const handlers = new Map();
  const listFor = (event) => handlers.get(String(event).toLowerCase()) || [];
  const emit = (event, ...args) => {
    for (const fn of listFor(event)) {
      try {
        fn(...args);
      } catch (e) {
        report(`mu.on("${event}")`, e);
      }
    }
  };

  let context = {};
  let vars = Object.create(null);
  let store = Object.create(null);
  let gmcpCache = Object.create(null);
  let msspCache = Object.create(null);

  const ANSI_RE = /\x1b(?:\][^\x07\x1b]*(?:\x07|\x1b\\)|\[[0-?]*[ -/]*[@-~]|[@-Z\\-_])/g;
  const stripAnsi = (text) => String(text).replace(ANSI_RE, '');

  // Runtime triggers & aliases (separate from config.toml).
  const runtimeTriggers = [];
  const runtimeAliases = [];
  let nextRuleId = 1;
  const compileRulePattern = (pattern, opts = {}) => {
    if (pattern instanceof RegExp) return pattern;
    const escaped = String(pattern).replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    return new RegExp(escaped, opts.caseSensitive ? '' : 'i');
  };

  const applyEffect = (effect, res) => {
    if (res === false) {
      effect.gag = true;
      return;
    }
    if (typeof res === 'string') {
      effect.rewrite = res;
      return;
    }
    if (res && typeof res === 'object') {
      if (res.gag === true) effect.gag = true;
      if (typeof res.text === 'string') effect.rewrite = res.text;
      if (typeof res.rewrite === 'string') effect.rewrite = res.rewrite;
      if (typeof res.fg === 'string') effect.fg = res.fg;
      if (typeof res.bg === 'string') effect.bg = res.bg;
      if (res.bold) effect.bold = true;
      if (res.italic) effect.italic = true;
      if (res.underline) effect.underline = true;
    }
  };

  const mu = {
    /** Sends text to the server as is. */
    send(text) {
      post('send', String(text));
    },
    /** Handles text as if you typed it: aliases and /commands apply. */
    input(text) {
      post('input', String(text));
    },
    /** Shows a line in the output. ANSI colour codes work. */
    echo(...parts) {
      post('display', parts.map(show).join(' '));
    },
    /** Shows a dimmed client message. */
    notice(...parts) {
      post('notice', parts.map(show).join(' '));
    },
    /** Speaks text aloud. */
    speak(...parts) {
      post('speak', parts.map(show).join(' '));
    },
    /** Handles a line as if the server sent it: triggers and hooks run on it. */
    receive(text) {
      post('receive', String(text));
    },
    /** Replaces what's in the input box. */
    setInput(text) {
      post('setinput', String(text));
    },
    /** Plays a sound file. */
    playSound(path) {
      post('sound', String(path));
    },
    /** Shows a desktop notification. notify(body) or notify(title, body). */
    notify(first, second) {
      if (second === undefined) post('notify', '', String(first));
      else post('notify', String(first), String(second));
    },
    /** Clears the output window. */
    clear() {
      post('clear');
    },
    /** Sets the status bar text. */
    statusText(text) {
      post('statustext', String(text));
    },
    /** Appends a note line to the active session log (if logging). */
    log(...parts) {
      post('log', parts.map(show).join(' '));
    },
    /** Removes ANSI/OSC escape sequences from text. */
    stripAnsi,
    /** Shows a line in a spawn window, creating it if needed. */
    spawn(window, text) {
      post('spawn', String(window), String(text));
    },
    /** Sends a GMCP message. `data` can be an object (sent as JSON) or a string. */
    gmcp(pkg, data) {
      const json = data === undefined ? null : typeof data === 'string' ? data : JSON.stringify(data);
      post('gmcp', String(pkg), json);
    },
    /** Looks up the latest GMCP value received for `pkg` (case-insensitive). */
    getGmcp(pkg) {
      const key = String(pkg).toLowerCase();
      return Object.hasOwn(gmcpCache, key) ? gmcpCache[key] : undefined;
    },
    get gmcpData() {
      return Object.assign({}, gmcpCache);
    },
    get mssp() {
      return Object.assign({}, msspCache);
    },
    /** Read-only mapper helpers. */
    map: {
      get room() {
        return context.room ?? null;
      },
      go(target) {
        post('mapgo', String(target));
      },
      here(target) {
        post('maphere', String(target));
      },
    },
    /** Persistent per-world JSON store (saved separately from config.toml). */
    store: {
      get(key, fallback) {
        const k = String(key);
        return Object.hasOwn(store, k) ? store[k] : fallback;
      },
      set(key, value) {
        const k = String(key);
        if (value === undefined || value === null) {
          delete store[k];
          post('storeset', k, null);
        } else {
          const cloned = JSON.parse(JSON.stringify(value));
          store[k] = cloned;
          post('storeset', k, cloned);
        }
      },
      delete(key) {
        const k = String(key);
        const had = Object.hasOwn(store, k);
        delete store[k];
        if (had) post('storeset', k, null);
        return had;
      },
      keys() {
        return Object.keys(store);
      },
      all() {
        return Object.assign({}, store);
      },
      clear() {
        store = Object.create(null);
        post('storeclear');
      },
    },
    /**
     * Listens for an event: "line" (return false to gag, string to rewrite, or {text,fg,bg,bold,italic,underline,gag}),
     * "receive", "send" (return a string to change the command, or false to drop it), "gmcp" (package, data),
     * "gmcp:Package" (data), "mssp", "subnegotiation", "connect" and "disconnect". Returns the handler, for mu.off.
     */
    on(event, fn) {
      if (typeof fn !== 'function') throw new TypeError('mu.on needs a function');
      const key = String(event).toLowerCase();
      handlers.set(key, [...listFor(key), fn]);
      return fn;
    },
    once(event, fn) {
      if (typeof fn !== 'function') throw new TypeError('mu.once needs a function');
      const wrapper = (...args) => {
        mu.off(event, wrapper);
        return fn(...args);
      };
      return mu.on(event, wrapper);
    },
    off(event, fn) {
      const key = String(event).toLowerCase();
      const list = listFor(key);
      const i = list.indexOf(fn);
      if (i < 0) return false;
      handlers.set(key, list.filter((_, idx) => idx !== i));
      return true;
    },
    offAll(event) {
      if (event === undefined) {
        handlers.clear();
      } else {
        handlers.delete(String(event).toLowerCase());
      }
    },
    /** Registers a runtime trigger (not written to config.toml). */
    trigger(pattern, fnOrOpts, extraOpts) {
      const opts = typeof fnOrOpts === 'function' ? Object.assign({}, extraOpts, { fn: fnOrOpts }) : Object.assign({}, fnOrOpts);
      const regex = compileRulePattern(pattern, opts);
      const entry = {
        id: opts.id ? String(opts.id) : `t${nextRuleId++}`,
        group: opts.group ? String(opts.group) : '',
        enabled: opts.enabled !== false,
        once: !!opts.once,
        gag: !!opts.gag,
        priority: Number.isFinite(Number(opts.priority)) ? Number(opts.priority) : 0,
        style: opts.style || (opts.fg || opts.bg || opts.bold || opts.italic || opts.underline ? opts : null),
        regex,
        fn: typeof opts.fn === 'function' ? opts.fn : null,
      };
      const existing = runtimeTriggers.findIndex((t) => t.id === entry.id);
      if (existing >= 0) runtimeTriggers[existing] = entry;
      else runtimeTriggers.push(entry);
      runtimeTriggers.sort((a, b) => b.priority - a.priority);
      return {
        id: entry.id,
        get enabled() { return entry.enabled; },
        enable() { entry.enabled = true; },
        disable() { entry.enabled = false; },
        remove() { return mu.removeTrigger(entry.id); },
      };
    },
    removeTrigger(id) {
      const i = runtimeTriggers.findIndex((t) => t.id === String(id));
      if (i < 0) return false;
      runtimeTriggers.splice(i, 1);
      return true;
    },
    enableTrigger(id, on = true) {
      const t = runtimeTriggers.find((x) => x.id === String(id));
      if (!t) return false;
      t.enabled = !!on;
      return true;
    },
    triggers() {
      return runtimeTriggers.map((t) => ({ id: t.id, group: t.group, enabled: t.enabled, once: t.once, priority: t.priority }));
    },
    /** Registers a runtime alias (not written to config.toml). */
    alias(pattern, fnOrReplacement, extraOpts) {
      const opts = Object.assign({}, extraOpts);
      const regex = pattern instanceof RegExp
        ? pattern
        : new RegExp(`^${String(pattern).replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}(?:\\s+(.*))?$`, opts.caseSensitive ? '' : 'i');
      const entry = {
        id: opts.id ? String(opts.id) : `a${nextRuleId++}`,
        enabled: opts.enabled !== false,
        regex,
        fn: typeof fnOrReplacement === 'function' ? fnOrReplacement : null,
        replacement: typeof fnOrReplacement === 'string' ? fnOrReplacement : null,
      };
      const existing = runtimeAliases.findIndex((a) => a.id === entry.id);
      if (existing >= 0) runtimeAliases[existing] = entry;
      else runtimeAliases.push(entry);
      return {
        id: entry.id,
        get enabled() { return entry.enabled; },
        enable() { entry.enabled = true; },
        disable() { entry.enabled = false; },
        remove() { return mu.removeAlias(entry.id); },
      };
    },
    removeAlias(id) {
      const i = runtimeAliases.findIndex((a) => a.id === String(id));
      if (i < 0) return false;
      runtimeAliases.splice(i, 1);
      return true;
    },
    enableAlias(id, on = true) {
      const a = runtimeAliases.find((x) => x.id === String(id));
      if (!a) return false;
      a.enabled = !!on;
      return true;
    },
    aliases() {
      return runtimeAliases.map((a) => ({ id: a.id, enabled: a.enabled }));
    },
    /** Named timers: setting a timer with the same name replaces the previous one. */
    setTimer(name, ms, fn, opts = {}) {
      const key = String(name);
      mu.clearTimer(key);
      const id = addTimer(fn, ms, !!opts.repeat, []);
      namedTimers.set(key, id);
      return key;
    },
    clearTimer(name) {
      const key = String(name);
      const id = namedTimers.get(key);
      if (id === undefined) return false;
      namedTimers.delete(key);
      timers.delete(id);
      return true;
    },
    timers() {
      return [...namedTimers.keys()];
    },
    get world() {
      return context.world;
    },
    get host() {
      return context.host;
    },
    get port() {
      return context.port;
    },
    get character() {
      return context.character ?? null;
    },
    get connected() {
      return !!context.connected;
    },
    get mcpActive() {
      return !!context.mcpActive;
    },
    /** Variables (the same ones as %name% and /set). Assigning saves them. */
    vars: new Proxy(
      Object.create(null),
      {
        get: (_, key) => (typeof key === 'string' && Object.hasOwn(vars, key) ? vars[key] : undefined),
        set: (_, key, value) => {
          if (typeof key !== 'string') return false;
          const str = String(value);
          vars[key] = str;
          post('setvar', key, str);
          return true;
        },
        deleteProperty: (_, key) => {
          if (typeof key !== 'string') return false;
          delete vars[key];
          post('setvar', key, null);
          return true;
        },
        has: (_, key) => typeof key === 'string' && Object.hasOwn(vars, key),
        ownKeys: () => Reflect.ownKeys(vars),
        getOwnPropertyDescriptor: (_, key) =>
          typeof key === 'string' && Object.hasOwn(vars, key)
            ? { value: vars[key], enumerable: true, configurable: true, writable: true }
            : undefined,
      },
    ),
  };

  const MAX_TIMER_MS = 2_147_483_647;
  const timers = new Map();
  const namedTimers = new Map();
  let nextTimer = 1;
  const addTimer = (fn, ms, repeat, args) => {
    if (typeof fn !== 'function') throw new TypeError('timers need a function');
    const raw = Number(ms);
    const delay = Number.isFinite(raw) ? Math.min(Math.max(0, raw), MAX_TIMER_MS) : 0;
    const id = nextTimer++;
    // Intervals of at least 10 ms, so a 0 ms interval can't spin.
    timers.set(id, { fn, args, due: nativeNow() + delay, interval: repeat ? Math.max(10, delay) : null });
    return id;
  };
  globalThis.setTimeout = (fn, ms, ...args) => addTimer(fn, ms, false, args);
  globalThis.setInterval = (fn, ms, ...args) => addTimer(fn, ms, true, args);
  globalThis.clearTimeout = globalThis.clearInterval = (id) => {
    timers.delete(id);
  };

  const log = (...parts) => mu.notice(...parts);
  globalThis.console = { log, info: log, debug: log, warn: log, error: (...parts) => post('error', parts.map(show).join(' ')) };
  globalThis.mu = mu;

  const hooks = {
    show,
    describe,
    setContext(json) {
      context = JSON.parse(json);
    },
    setVars(json) {
      vars = Object.assign(Object.create(null), JSON.parse(json));
    },
    setStore(json) {
      try {
        store = Object.assign(Object.create(null), JSON.parse(json));
      } catch {
        store = Object.create(null);
      }
    },
    receive(text) {
      emit('receive', text);
    },
    line(text) {
      const effect = { gag: false };
      let current = text;
      const toRemove = [];
      for (const trig of [...runtimeTriggers]) {
        if (!trig.enabled) continue;
        const m = trig.regex.exec(current);
        if (!m) continue;
        if (trig.gag) effect.gag = true;
        if (trig.style) applyEffect(effect, trig.style);
        if (trig.fn) {
          try {
            const res = trig.fn(m, current);
            applyEffect(effect, res);
            if (typeof effect.rewrite === 'string') current = stripAnsi(effect.rewrite);
          } catch (e) {
            report(`mu.trigger("${trig.id}")`, e);
          }
        }
        if (trig.once) toRemove.push(trig.id);
      }
      for (const id of toRemove) mu.removeTrigger(id);
      for (const fn of listFor('line')) {
        try {
          const res = fn(current);
          applyEffect(effect, res);
          if (typeof effect.rewrite === 'string') current = stripAnsi(effect.rewrite);
        } catch (e) {
          report('mu.on("line")', e);
        }
      }
      return JSON.stringify(effect);
    },
    send(text) {
      let command = text;
      for (const alias of [...runtimeAliases]) {
        if (!alias.enabled) continue;
        const m = alias.regex.exec(command);
        if (!m) continue;
        try {
          let result;
          if (alias.fn) {
            result = alias.fn(m, command);
          } else if (alias.replacement !== null) {
            result = alias.replacement.replace(/\$(\d+|\*)/g, (_, k) => (k === '*' ? m[1] || '' : m[Number(k)] || ''));
          }
          if (result === false || result === null) return null;
          if (typeof result === 'string') command = result;
        } catch (e) {
          report(`mu.alias("${alias.id}")`, e);
        }
      }
      for (const fn of listFor('send')) {
        try {
          const result = fn(command);
          if (result === false || result === null) return null;
          if (typeof result === 'string') command = result;
        } catch (e) {
          report('mu.on("send")', e);
        }
      }
      return command;
    },
    gmcp(pkg, data) {
      let parsed = null;
      try {
        parsed = data === '' ? null : JSON.parse(data);
      } catch {
        parsed = data;
      }
      gmcpCache[String(pkg).toLowerCase()] = parsed;
      emit('gmcp', pkg, parsed);
      emit(`gmcp:${pkg}`, parsed);
    },
    mssp(json) {
      let parsed = {};
      try {
        parsed = JSON.parse(json);
      } catch {}
      msspCache = parsed;
      emit('mssp', parsed);
    },
    subnegotiation(option, json) {
      let bytes = [];
      try {
        bytes = JSON.parse(json);
      } catch {}
      emit('subnegotiation', option, bytes);
    },
    event(name) {
      if (name === 'disconnect') {
        gmcpCache = Object.create(null);
        msspCache = Object.create(null);
      }
      emit(name);
    },
    status() {
      let listeners = 0;
      for (const list of handlers.values()) listeners += list.length;
      return `Listeners: ${listeners} · Timers: ${timers.size} (${namedTimers.size} named) · Runtime triggers: ${runtimeTriggers.length} · Runtime aliases: ${runtimeAliases.length}`;
    },
    call(name, argsJson) {
      if (name.startsWith('beipmu:')) {
        try {
          globalThis.__beipmu.callTrigger(name.slice(7), JSON.parse(argsJson));
        } catch (e) {
          report(name.slice(7), e);
        }
        return;
      }
      const fn = globalThis[name];
      if (typeof fn !== 'function') {
        post('error', `trigger script "${name}" isn't a function. Define it with function ${name}(line, ...groups) { ... }`);
        return;
      }
      try {
        fn(...JSON.parse(argsJson));
      } catch (e) {
        report(name, e);
      }
    },
    tick(now) {
      const due = [...timers.entries()].filter(([, t]) => t.due <= now).sort((a, b) => a[1].due - b[1].due);
      for (const [id, timer] of due) {
        if (!timers.has(id)) continue; // Cleared by an earlier timer.
        if (timer.interval === null) {
          timers.delete(id);
          for (const [k, v] of namedTimers.entries()) if (v === id) namedTimers.delete(k);
        } else {
          const next = timer.due + timer.interval;
          timer.due = next <= now ? now + timer.interval : next;
        }
        try {
          timer.fn(...timer.args);
        } catch (e) {
          report('timer', e);
        }
      }
    },
    nextDue() {
      let min = -1;
      for (const t of timers.values()) if (min < 0 || t.due < min) min = t.due;
      return min;
    },
  };
  Object.defineProperty(globalThis, '__mu', { value: hooks, writable: false, configurable: false, enumerable: false });
})();
