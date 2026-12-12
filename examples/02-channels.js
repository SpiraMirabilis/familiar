// Choose this file as a world's script in Connect. It copies selected channels
// into separate windows and keeps the original lines in your main window.
// Try it without waiting for chat by typing /@copyChannel("[Guild] Mira: Hello!")

function copyChannel(line) {
  // Capture the name between the opening brackets and the message after them.
  const match = /^\[([^\]]+)\]\s+(.+)$/.exec(line);
  if (!match) return;

  const [, channel, message] = match;
  // Edit this list to match the channel names your game uses.
  // A fixed list keeps unexpected bracketed text from opening new windows.
  if (['Guild', 'Trade'].includes(channel)) {
    mu.spawn(channel, message);
  }
}

mu.on('line', copyChannel);
