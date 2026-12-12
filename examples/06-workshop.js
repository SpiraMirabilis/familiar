// !craft demo       Plan two carts with a few parts already in stock.
// !craft list       Show the recipe names.
// !craft 2 cart     Plan enough to have two carts, counting any you already own.
//
// Edit this recipe book for your game. Use lowercase names, positive whole
// numbers and singular item names matching 05-inventory.js. Items without a
// recipe are raw materials. Only the plan is displayed. No game commands run.
//
// The planner reads the last inventory saved by example 05 for this character.
// It also works with no inventory. To run both scripts, put them in one file.
(() => {
  const recipes = new Map([
    ['plank', { makes: 3, needs: { log: 1 } }],
    ['nail',  { makes: 4, needs: { iron: 1 } }],
    ['wheel', { makes: 1, needs: { plank: 2, nail: 3 } }],
    ['cart',  { makes: 1, needs: { wheel: 2, plank: 3, nail: 2 } }],
  ]);

  function plan(product, quantity, inventory) {
    const stock = new Map(inventory); // Spend a copy, never the saved inventory.
    const shopping = new Map();
    const steps = [];
    const path = [];

    function requireItem(name, count) {
      // Use existing parts and leftovers from earlier batches exactly once.
      const available = stock.get(name) || 0;
      const used = Math.min(count, available);
      stock.set(name, available - used);
      const missing = count - used;
      if (!missing) return;

      const recipe = recipes.get(name);
      if (!recipe) {
        shopping.set(name, (shopping.get(name) || 0) + missing);
        return;
      }

      // A shared ingredient is fine. A recipe that requires itself isn't.
      if (path.includes(name)) {
        throw new Error('Recipe loop: ' + [...path, name].join(' -> '));
      }
      path.push(name);
      const batches = Math.ceil(missing / recipe.makes);
      for (const [ingredient, amount] of Object.entries(recipe.needs)) {
        requireItem(ingredient, batches * amount);
      }
      path.pop();

      // Add each step after its ingredients so the list is in crafting order.
      const output = batches * recipe.makes;
      stock.set(name, output - missing);
      steps.push('Make ' + output + ' ' + name + ' (' + batches + 'x recipe)');
    }

    requireItem(product, quantity);
    return { shopping, steps };
  }

  function show(product, quantity, inventory) {
    const { shopping, steps } = plan(product, quantity, inventory);
    const write = text => mu.spawn('Workshop', text);
    write('Goal: ' + quantity + ' ' + product);
    if (!steps.length) return write('Already in stock.');
    const materials = [...shopping].map(([name, count]) => count + ' ' + name);
    write('Gather: ' + (materials.join(', ') || 'nothing'));
    steps.forEach((step, i) => write((i + 1) + '. ' + step));
  }

  mu.alias('!craft', ([, arg = '']) => {
    const request = arg.trim().toLowerCase();
    const match = /^([1-9]\d{0,2})\s+(.+)$/.exec(request);
    try {
      if (request === 'demo') {
        show('cart', 2, [['wheel', 1], ['iron', 1]]);
      } else if (request === 'list') {
        mu.notice([...recipes.keys()].join(', '));
      } else if (match && recipes.has(match[2])) {
        const key = 'example.bags:' + (mu.character || '');
        show(match[2], Number(match[1]), mu.store.get(key, []));
      } else {
        mu.notice('Try !craft 2 cart, !craft list or !craft demo');
      }
    } catch (error) {
      mu.notice(error.message);
    }
    return false;
  });
})();
