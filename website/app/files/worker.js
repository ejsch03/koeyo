// Starts koeyo in a worker (see client/src/web/workers.rs). The page has the program ready, and
// hands it over.
import start from './koeyo.js';

onmessage = ({ data }) => {
  onmessage = null;
  start({ module_or_path: data });
};
