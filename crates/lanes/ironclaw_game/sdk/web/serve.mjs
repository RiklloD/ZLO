#!/usr/bin/env node
// Serves the game's folder on this computer while it is made: node zlo/serve.mjs PORT
import { createReadStream, realpathSync, statSync } from 'node:fs';
import { createServer } from 'node:http';
import { extname, join, normalize, resolve, sep } from 'node:path';

const root = realpathSync(resolve('.'));
// A variant borrows the packages of the game it was made from: ZLO names them.
const packages = (() => { try { return realpathSync(process.env.ZLO_GAME_PACKAGES || ''); } catch { return null; } })();
const within = (file, folder) => folder !== null && (file === folder || file.startsWith(folder + sep));
const port = Number(process.argv[2] || process.env.PORT || 8080);
const kinds = { '.html': 'text/html', '.js': 'text/javascript', '.mjs': 'text/javascript', '.css': 'text/css', '.json': 'application/json', '.png': 'image/png', '.jpg': 'image/jpeg', '.jpeg': 'image/jpeg', '.webp': 'image/webp', '.gif': 'image/gif', '.svg': 'image/svg+xml', '.wav': 'audio/wav', '.ogg': 'audio/ogg', '.mp3': 'audio/mpeg', '.wasm': 'application/wasm', '.glb': 'model/gltf-binary', '.gltf': 'model/gltf+json', '.woff2': 'font/woff2', '.ttf': 'font/ttf' };

createServer((request, response) => {
  const refuse = code => { response.writeHead(code); response.end(); };
  let path;
  try { path = normalize(decodeURIComponent(new URL(request.url, 'http://x').pathname)); } catch { return refuse(400); }
  let file = join(root, path);
  // Nothing outside the game, and none of its hidden files.
  if (!within(file, root) || path.split(/[\\/]/).some(p => p.startsWith('.'))) return refuse(404);
  try {
    if (statSync(file).isDirectory()) file = join(file, 'index.html');
    // Nor where a link leads out of it.
    file = realpathSync(file);
    if (!within(file, root) && !within(file, packages)) return refuse(404);
    const { size } = statSync(file);
    response.writeHead(200, { 'content-type': kinds[extname(file).toLowerCase()] || 'application/octet-stream', 'content-length': size, 'cache-control': 'no-store' });
    createReadStream(file).on('error', () => response.destroy()).pipe(response);
  } catch { refuse(404); }
}).listen(port, '127.0.0.1', () => console.log(`serving http://127.0.0.1:${port}/`));
