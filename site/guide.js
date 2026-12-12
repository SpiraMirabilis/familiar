// The playground works offline and never sends or stores what the player types.
const input = document.querySelector('#phrase');
const transcript = [
  'The bell above the shop door rings.',
  'Mira pages you, “Ready for the crypt?”',
  '[Market] Soot offers a silver key.',
  'Mira waves from the gate.',
  'Kip pages you, “I have a lantern.”'
];
const output = document.querySelector('#matches');
const command = document.querySelector('#watch-command');
function update() {
  const phrase = input.value.trim();
  output.replaceChildren();
  let count = 0;
  for (const line of transcript) {
    const li = document.createElement('li');
    const start = line.toLowerCase().indexOf(phrase.toLowerCase());
    if (phrase && start >= 0) {
      const mark = document.createElement('mark');
      mark.textContent = line.slice(start, start + phrase.length);
      li.append(line.slice(0, start), mark, line.slice(start + phrase.length));
      li.className = 'matched';
      count++;
    } else li.textContent = line;
    output.append(li);
  }
  document.querySelector('#count').textContent = count + (count === 1 ? ' line copied' : ' lines copied');
  const literal = phrase.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  command.textContent = phrase ? '/inbox watch Practice (?i)' + literal : 'Enter a word or phrase above.';
  document.querySelector('#copy').disabled = !phrase;
  document.querySelector('#copy').textContent = 'Copy command';
}
if (input) {
  input.addEventListener('input', update);
  document.querySelectorAll('[data-phrase]').forEach(button => button.addEventListener('click', () => {
    input.value = button.dataset.phrase;
    update();
  }));
  document.querySelector('#copy').addEventListener('click', async event => {
    const button = event.currentTarget;
    try {
      await navigator.clipboard.writeText(command.textContent);
      button.textContent = 'Copied';
    } catch {
      const range = document.createRange();
      range.selectNodeContents(command);
      window.getSelection().removeAllRanges();
      window.getSelection().addRange(range);
      button.textContent = 'Selected · use Copy';
    }
  });
  update();
}
const chapters = document.querySelectorAll('.chapters section');
if ('IntersectionObserver' in window && chapters.length) {
  const observer = new IntersectionObserver(entries => {
    for (const entry of entries) if (entry.isIntersecting) {
      document.querySelectorAll('.contents a').forEach(a => {
        if (a.hash === '#' + entry.target.id) a.setAttribute('aria-current', 'location');
        else a.removeAttribute('aria-current');
      });
    }
  }, { rootMargin: '-15% 0px -65% 0px' });
  chapters.forEach(section => observer.observe(section));
}
