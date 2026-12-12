// Choose this file as a world's script in Connect. Type "ii" to send "inventory".
// Change the words in quotes to suit your game. Use /script reload after editing.

mu.on('send', (command) => {
  // Only replace a whole command. "say ii" still goes through unchanged.
  if (command === 'ii') return 'inventory';
  if (command === 'eq') return 'equipment';
  // Returning nothing leaves the command alone.
});
