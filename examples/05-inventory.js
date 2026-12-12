// Type !bags demo to compare two sample inventories, or !bags to see saved items.
// To track actual items, ask the game for an inventory. Adapt the three patterns
// below to its exact output. For example, this is one complete reply:
//
// You are carrying:
//   2 x plank
//   1 x iron
// End of inventory.
//
// A partial reply must never replace the last complete one. Even an empty bag
// needs a header and footer. The original lines stay visible in the main window.
(() => {
  const header = /^You are carrying:$/;
  const item = /^\s+([1-9]\d{0,5}) x (.+)$/;
  const footer = /^End of inventory\.$/;
  const key = () => 'example.bags:' + (mu.character || '');
  const saved = () => new Map(mu.store.get(key(), []));
  const timer = 'example.bags.timeout';
  let pending = null;

  function compare(before, after) {
    const names = new Set([...before.keys(), ...after.keys()]);
    const changes = [];
    for (const name of names) {
      const delta = (after.get(name) || 0) - (before.get(name) || 0);
      if (delta) changes.push((delta > 0 ? '+' : '') + delta + ' ' + name);
    }
    mu.spawn('Inventory', changes.join(', ') || 'No changes.');
  }

  function reset() {
    pending = null;
    mu.clearTimer(timer);
  }

  function abort() {
    reset();
    mu.notice('Incomplete inventory. Kept the previous list.');
  }

  mu.on('disconnect', reset);
  mu.on('line', line => {
    if (header.test(line)) {
      pending = new Map();
      mu.setTimer(timer, 10000, abort);
      return;
    }
    if (!pending) return;

    if (footer.test(line)) {
      const complete = pending;
      reset();
      compare(saved(), complete);
      // Store pairs because a JavaScript Map doesn't directly serialize to JSON.
      mu.store.set(key(), [...complete]);
      return;
    }

    // Reject unexpected lines rather than silently losing items. Add explicit
    // exceptions here if your game interleaves chat or prompts with the list.
    const match = item.exec(line);
    if (!match || !match[2].trim()) return abort();
    const name = match[2].trim().toLowerCase();
    pending.set(name, (pending.get(name) || 0) + Number(match[1]));
  });

  mu.alias('!bags', ([, arg]) => {
    if (arg === 'demo') {
      compare(new Map([['plank', 2], ['iron', 1]]), new Map([['plank', 3], ['rope', 2]]));
    } else {
      const items = saved();
      if (!items.size) mu.notice('No items saved.');
      for (const [name, count] of items) mu.spawn('Inventory', count + ' x ' + name);
    }
    return false;
  });
})();
