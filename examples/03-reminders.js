// Choose this file as a world's script in Connect. Try these local commands:
//   !remind 5s check the ferry
//   !remind 10m stretch
//   !remind list
//   !remind cancel stretch
// Reuse a label to change its timer. Reloading scripts clears all reminders.

// Use a prefix so we only list and cancel our own timers.
const reminderPrefix = 'reminder:';

function handleReminder(request) {
  if (request === 'list') {
    const labels = mu.timers()
      .filter(name => name.startsWith(reminderPrefix))
      .map(name => name.slice(reminderPrefix.length));
    mu.notice(labels.length ? labels.join(', ') : 'No reminders set.');
    return;
  }

  if (request.startsWith('cancel ')) {
    const label = request.slice(7).trim();
    const cancelled = mu.clearTimer(reminderPrefix + label);
    mu.notice(cancelled ? `Cancelled: ${label}` : `No reminder named ${label}.`);
    return;
  }

  const match = /^(\d+)([sm])\s+(.+)$/.exec(request);
  if (!match) {
    mu.notice('Try !remind 30s ferry, !remind list or !remind cancel ferry');
    return;
  }

  const [, amount, unit, label] = match;
  const seconds = Number(amount) * (unit === 'm' ? 60 : 1);
  if (seconds < 1 || seconds > 86400) {
    mu.notice('Choose a delay from 1 second to 24 hours.');
    return;
  }

  // Familiar replaces a timer with the same name and removes it when it fires.
  mu.setTimer(reminderPrefix + label, seconds * 1000, () => {
    mu.echo(`Reminder: ${label}`);
  });
  mu.notice(`In ${amount}${unit}: ${label}`);
}

mu.on('send', (command) => {
  if (!/^!remind(?:\s|$)/.test(command)) return;
  handleReminder(command.slice('!remind'.length).trim());
  return false; // Keep the command local, even if the syntax was wrong.
});
