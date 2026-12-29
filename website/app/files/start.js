// Starts koeyo on the page.
import start from './koeyo.js';

try {
  await start();
} catch (e) {
  // (A koeyo that started, and then found that it can't go on, has said why.)
  const says = document.getElementById('says');
  if (says && !says.dataset.done) {
    says.textContent = `koeyo can't start here: ${e.message ?? e}`;
  }
  throw e;
}
