// Vite-only loopback proxy to the running desktop. Native commands remain the
// authority for validation, locks, worker lifecycle, and real configuration.
import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { spawn } from 'node:child_process';

export function browserPreview(options = {}) {
  const root = options.sourceRoot ?? path.join(process.env.LOCALAPPDATA ?? os.homedir(), 'ca.sekhrit.tiktok-archiver');
  const descriptor = path.join(root, 'control', 'browser-dev.json');
  let library;
  async function native(command, args = {}) {
    if (!fs.existsSync(descriptor)) throw new Error('Start the installed desktop with --browser-dev to connect this browser.');
    const bridge = JSON.parse(fs.readFileSync(descriptor, 'utf8'));
    if (!Number.isInteger(bridge.port) || bridge.port < 1 || bridge.port > 65535 || !/^[a-f0-9]{64}$/.test(bridge.token)) throw new Error('Invalid local desktop bridge');
    const response = await fetch(`http://127.0.0.1:${bridge.port}/invoke`, {
      method: 'POST', headers: { 'Content-Type': 'application/json', 'X-TTA-Dev-Token': bridge.token },
      body: JSON.stringify({ command, args }), signal: AbortSignal.timeout(60000),
    });
    const value = await response.json();
    if (!response.ok) throw new Error(value.error || 'Desktop command failed');
    if (command === 'snapshot') library = { time: Date.now(), root: value.config.download_dir, paths: new Set(value.videos.filter(v => v.status === 'downloaded').map(v => v.path)) };
    return value;
  }
  const json = (res, status, value) => { res.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' }); res.end(JSON.stringify(value)); };
  async function middleware(req, res, next) {
    if (!req.url?.startsWith('/__preview/')) return next();
    try {
      const host = req.headers.host;
      if (!host || !/^(localhost|127\.0\.0\.1)(:\d+)?$/.test(host) || (req.headers.origin && new URL(req.headers.origin).host !== host)) return json(res, 403, { error: 'Local browser requests only' });
      const url = new URL(req.url, `http://${host}`);
      if (url.pathname === '/__preview/reload' && req.method === 'POST') {
        options.reload?.();
        return json(res, 200, { reloaded: true });
      }
      if (url.pathname === '/__preview/media' && ['GET', 'HEAD'].includes(req.method)) {
        if (!library || Date.now() - library.time > 30000) await native('snapshot');
        const target = url.searchParams.get('path');
        if (!target || !library.paths.has(target)) return json(res, 404, { error: 'Archive video not found' });
        const real = fs.realpathSync(target), relative = path.relative(fs.realpathSync(library.root), real);
        if (relative.startsWith('..') || path.isAbsolute(relative)) return json(res, 403, { error: 'Outside the archive' });
        const size = fs.statSync(real).size;
        if (!size) return json(res, 404, { error: 'Empty archive file' });
        let start = 0, end = size - 1, status = 200;
        if (req.headers.range) {
          const match = /^bytes=(\d*)-(\d*)$/.exec(req.headers.range);
          if (!match || (!match[1] && !match[2])) { res.writeHead(416, { 'Content-Range': `bytes */${size}` }); return res.end(); }
          start = match[1] ? Number(match[1]) : Math.max(0, size - Number(match[2]));
          end = match[1] && match[2] ? Math.min(Number(match[2]), size - 1) : size - 1;
          if (start >= size || end < start) { res.writeHead(416, { 'Content-Range': `bytes */${size}` }); return res.end(); }
          status = 206;
        }
        res.writeHead(status, { 'Content-Type': 'video/mp4', 'Accept-Ranges': 'bytes', 'Content-Length': end - start + 1, ...(status === 206 ? { 'Content-Range': `bytes ${start}-${end}/${size}` } : {}) });
        if (req.method === 'HEAD') return res.end();
        const stream = fs.createReadStream(real, { start, end });
        stream.on('error', () => res.destroy()); res.on('close', () => stream.destroy()); return stream.pipe(res);
      }
      if (url.pathname !== '/__preview/invoke' || req.method !== 'POST') return json(res, 404, { error: 'Unknown browser route' });
      if (!req.headers['content-type']?.startsWith('application/json')) return json(res, 415, { error: 'JSON required' });
      let body = '';
      for await (const chunk of req) { body += chunk; if (body.length > 2 * 1024 * 1024) return json(res, 413, { error: 'Request too large' }); }
      const { command, args = {} } = JSON.parse(body);
      json(res, 200, await native(command, args));
    } catch (error) { if (!res.headersSent) json(res, 400, { error: error.message }); else res.destroy(); }
  }
  return { name: 'browser-preview', apply: 'serve',
    async handleHotUpdate({ file, server, modules, timestamp, read }) {
      const relative = path.relative(server.config.root, file).split(path.sep).join('/');
      if (!relative.startsWith('ui/') || !/\.(tsx?|css)$/.test(relative)) return;
      await read();
      const invalidated = new Set();
      for (const mod of modules) server.moduleGraph.invalidateModule(mod, invalidated, timestamp, true);
      // Finish transforming the changed module before refreshing the page.
      await server.transformRequest(`/${relative}`);
      server.ws.send({ type: 'full-reload' });
      return [];
    },
    configureServer(server) {
    options.reload = () => server.ws.send({ type: 'full-reload' });
    const exe = options.desktopExe ?? path.join(process.env.LOCALAPPDATA ?? os.homedir(), 'TikTok Archiver', 'tiktok-archiver-desktop.exe');
    if (fs.existsSync(exe)) {
      const child = spawn(exe, ['--browser-dev', '--background'], { detached: true, stdio: 'ignore', windowsHide: true });
      child.on('error', () => {}); child.unref();
    }
    server.middlewares.use(middleware);
  } };
}

export function reloadBrowserAfterBuild() {
  let written = false;
  return { name: 'browser-reload-after-build', apply: 'build',
    writeBundle() { written = true; },
    async closeBundle() {
      if (written) await fetch('http://127.0.0.1:1421/__preview/reload', {
        method: 'POST', signal: AbortSignal.timeout(2000),
      }).catch(() => {});
    },
  };
}
