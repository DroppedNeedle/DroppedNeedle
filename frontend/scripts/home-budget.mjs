// Holds the built web UI to three size budgets at PR time:
//   1. Signed-in Home static import closure (file count, brotli bytes, kept-off libs).
//   2. Total uncompressed size of `build/` (matching `web-ui` in server/size-budget.txt).
//   3. Single largest brotli-compressed JS chunk in the client output.
//
// Run from frontend/ after `pnpm run build`:
//   node scripts/home-budget.mjs
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { constants, brotliCompressSync } from 'node:zlib';

// The numbers measured when this check was added, plus about 10%. Raise one
// only for a change that has to load on Home; say why in its commit.
const MAX_FILES = 100;
// Lowered from 296,000 on 2026-12-20: health problem messages load on demand,
// so Home is back under the ceiling from before the album-place tiles.
const MAX_BROTLI_BYTES = 292_000;

// Matches `web-ui 8.5` in server/size-budget.txt (decimal MB: 1,000,000 bytes).
const MAX_BUILD_BYTES = 8_500_000;

// Measured largest client JS chunk (lazy CodeMirror chunk, `_app/immutable/chunks/Cn2nZRsD.js`
// at 111,525 brotli bytes / 108.9 KB) plus ~10% headroom.
const MAX_SINGLE_JS_CHUNK_BROTLI_BYTES = 123_000;

// Libraries kept off Home, each known by a string its build always keeps.
const KEPT_OFF = [
	{ name: 'marked', mark: 'input parameter is undefined or null' },
	{ name: 'dompurify', mark: 'SAFE_FOR_TEMPLATES' },
	{ name: '@codemirror', mark: 'cm-editor' },
	{ name: 'card-bridge-host', mark: 'dn:card-bridge-host' },
	{ name: 'uqr', mark: 'Data too long' },
	{ name: 'problemText', mark: 'No nightly backup for two days.' },
	{ name: 'autoeq-catalog', mark: 'AUTOEQ_CATALOG_V1' },
	{ name: 'speakers-ui', mark: 'data-speakers-remote' }
];

const BUILD_DIR = 'build';
const OUTPUT = '.svelte-kit/output/client';
const NODES = '.svelte-kit/generated/client-optimized/nodes';
const SHELL = 'src/lib/shell/AuthenticatedAppShell.svelte';

const manifest = JSON.parse(readFileSync(join(OUTPUT, '.vite/manifest.json'), 'utf8'));

function brotliSize(bytes) {
	return brotliCompressSync(bytes, {
		params: { [constants.BROTLI_PARAM_QUALITY]: constants.BROTLI_MAX_QUALITY }
	}).length;
}

function listFiles(dir) {
	const found = [];
	for (const entry of readdirSync(dir, { recursive: true, encoding: 'utf8' })) {
		const full = join(dir, entry);
		const stat = statSync(full);
		if (stat.isFile()) found.push({ rel: entry.replaceAll('\\', '/'), full, size: stat.size });
	}
	return found;
}

// The generated node file for a route component names its source.
function nodeFor(component) {
	for (const file of readdirSync(NODES)) {
		if (readFileSync(join(NODES, file), 'utf8').includes(`/${component}"`)) {
			return `${NODES}/${file}`;
		}
	}
	throw new Error(`no route node loads ${component}`);
}

// Every route node is an entry too; the page itself starts from these two.
const START = Object.keys(manifest).find((key) => key.endsWith('/kit/src/runtime/client/entry.js'));
if (!START) throw new Error('the manifest has no start entry');

const roots = [
	START,
	'.svelte-kit/generated/client-optimized/app.js',
	nodeFor('src/routes/+layout.svelte'),
	nodeFor('src/routes/+page.svelte'),
	SHELL
];

const files = new Set();
const seen = new Set();
function follow(key) {
	if (seen.has(key)) return;
	seen.add(key);
	const chunk = manifest[key];
	if (!chunk) throw new Error(`the manifest has no ${key}`);
	files.add(chunk.file);
	for (const css of chunk.css ?? []) files.add(css);
	for (const imported of chunk.imports ?? []) follow(imported);
}
roots.forEach(follow);

let js = 0;
let css = 0;
let brotli = 0;
const found = new Set();
for (const file of files) {
	const bytes = readFileSync(join(OUTPUT, file));
	if (file.endsWith('.css')) css += 1;
	else js += 1;
	brotli += brotliSize(bytes);
	const text = bytes.toString('utf8');
	for (const library of KEPT_OFF) if (text.includes(library.mark)) found.add(library.name);
}

const buildFiles = listFiles(BUILD_DIR);
const buildBytes = buildFiles.reduce((sum, entry) => sum + entry.size, 0);

let largestChunk = { rel: '', brotli: 0 };
for (const entry of listFiles(OUTPUT)) {
	if (!entry.rel.endsWith('.js')) continue;
	const size = brotliSize(readFileSync(entry.full));
	if (size > largestChunk.brotli) largestChunk = { rel: entry.rel, brotli: size };
}

const total = js + css;
console.log(
	`signed-in Home: ${total} files (${js} JS, ${css} CSS), ${(brotli / 1024).toFixed(1)} KB brotli`
);
console.log(`Home budget: ${MAX_FILES} files, ${(MAX_BROTLI_BYTES / 1024).toFixed(1)} KB brotli`);
console.log(
	`total build/: ${(buildBytes / 1_000_000).toFixed(2)} MB (${buildFiles.length} files), budget ${(MAX_BUILD_BYTES / 1_000_000).toFixed(1)} MB`
);
console.log(
	`largest JS chunk: ${largestChunk.rel} at ${(largestChunk.brotli / 1024).toFixed(1)} KB (${largestChunk.brotli} B) brotli, budget ${(MAX_SINGLE_JS_CHUNK_BROTLI_BYTES / 1024).toFixed(1)} KB`
);

const failures = [];
if (total > MAX_FILES) failures.push(`${total} files is over the budget of ${MAX_FILES}`);
if (brotli > MAX_BROTLI_BYTES) {
	failures.push(`${brotli} brotli bytes is over the budget of ${MAX_BROTLI_BYTES}`);
}
if (buildBytes > MAX_BUILD_BYTES) {
	failures.push(
		`build/ is ${(buildBytes / 1_000_000).toFixed(2)} MB, over the ${(MAX_BUILD_BYTES / 1_000_000).toFixed(1)} MB budget`
	);
}
if (largestChunk.brotli > MAX_SINGLE_JS_CHUNK_BROTLI_BYTES) {
	failures.push(
		`largest JS chunk ${largestChunk.rel} is ${largestChunk.brotli} brotli bytes, over the budget of ${MAX_SINGLE_JS_CHUNK_BROTLI_BYTES}`
	);
}
for (const name of found) failures.push(`${name} is loaded on Home`);
for (const failure of failures) console.error(`FAIL: ${failure}`);
process.exit(failures.length > 0 ? 1 : 0);
