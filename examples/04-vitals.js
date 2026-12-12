// Type !vitals demo for a simulated dip and recovery, or !vitals for live values.
// Games can send just the fields that changed in each GMCP Char.Vitals packet.
// Adjust these field names and percentage thresholds to match your game.
(() => {
  const gauges = [
    { name: 'Health', value: 'hp', max: 'maxhp', low: 25, recover: 40 },
    { name: 'Mana', value: 'mana', max: 'maxmana', low: 15, recover: 30 },
  ];

  function reading(value) {
    if (typeof value === 'string' && value.trim()) value = Number(value);
    return Number.isFinite(value) && value >= 0 ? value : undefined;
  }

  function update(state, packet) {
    for (const gauge of gauges) {
      const { name, value, max, low, recover } = gauge;
      const meter = state.get(name) || { warning: false };
      if (value in packet) meter.current = reading(packet[value]);
      if (max in packet) meter.capacity = reading(packet[max]);
      state.set(name, meter);
      if (meter.current === undefined || !meter.capacity) continue;

      // Don't repeat the alert if the reading bounces between 24% and 26%.
      const percent = 100 * meter.current / meter.capacity;
      if (!meter.warning && percent <= low) {
        meter.warning = true;
        mu.echo(name + ' low: ' + meter.current + '/' + meter.capacity);
      } else if (meter.warning && percent >= recover) {
        meter.warning = false;
        mu.echo(name + ' recovered: ' + meter.current + '/' + meter.capacity);
      }
    }
  }

  const live = new Map();
  mu.on('gmcp:Char.Vitals', packet => {
    if (packet && typeof packet === 'object') update(live, packet);
  });
  mu.on('disconnect', () => live.clear());

  mu.alias('!vitals', ([, arg]) => {
    if (arg === 'demo') {
      const sample = new Map(); // Never mix demo readings into the real session.
      update(sample, { hp: 80, maxhp: 100 });
      for (const hp of [24, 26, 23, 40]) update(sample, { hp });
    } else {
      for (const { name } of gauges) {
        const meter = live.get(name);
        mu.notice(name + ': ' + (meter?.current ?? '?') + '/' + (meter?.capacity || '?'));
      }
    }
    return false;
  });
})();
