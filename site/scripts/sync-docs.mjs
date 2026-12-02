// Copies the published English (`docs/`) and Russian (`docs/ru/`) pages into Starlight's content
// directory: the H1 becomes the title, links to other pages become locale-aware site URLs, other
// repository links point at GitHub, and brand images are copied into `public/brand`.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { BASE, PAGES, REPO, RU_PAGES } from '../pages.mjs';

const LINK = /(\]\(|(?:src|srcset|href)=")([^)"\s]+)/g;

/** Rewrites one page; `exists(repoPath)` returns `'file'`, `'dir'`, or `null`. */
export function rewrite(text, source, exists, locale = 'en') {
	const [first, ...rest] = text.split('\n');
	const title = first.match(/^# (.+)$/)?.[1];
	if (!title) throw new Error(`${source}: the first line must be the H1 title`);
	const images = new Set();
	let fence = false;
	const body = rest
		.map((line) => {
			if (/^\s*```/.test(line)) fence = !fence;
			if (fence) return line;
			return line.replace(LINK, (_, open, target) => open + url(target, source, exists, images, locale));
		})
		.join('\n');
	const front = `---\ntitle: ${JSON.stringify(title)}\neditUrl: ${REPO}/edit/main/${source}\n---\n`;
	return { text: front + body, images };
}

function url(target, source, exists, images, locale) {
	if (/^([a-z][a-z0-9+.-]*:|#|\/)/i.test(target)) return target;
	const [file, anchor] = target.split('#');
	const repoPath = path.posix.normalize(path.posix.join(path.posix.dirname(source), file)).replace(/\/$/, '');
	const hash = anchor === undefined ? '' : `#${anchor}`;
	const kind = exists(repoPath);
	if (!kind) throw new Error(`${source}: link to missing ${target} (resolved: ${repoPath})`);
	const pageMap = locale === 'ru' ? RU_PAGES : PAGES;
	const prefix = locale === 'ru' ? `${BASE}/ru/` : `${BASE}/`;
	if (pageMap.has(repoPath)) {
		const slug = pageMap.get(repoPath);
		return `${prefix}${slug ? `${slug}/` : ''}${hash}`;
	}
	if (PAGES.has(repoPath)) {
		const slug = PAGES.get(repoPath);
		return `${BASE}/${slug ? `${slug}/` : ''}${hash}`;
	}
	if (repoPath.startsWith('docs/brand/') && repoPath.endsWith('.png')) {
		images.add(repoPath);
		return `${BASE}/brand/${path.posix.basename(repoPath)}`;
	}
	return `${REPO}/${kind === 'dir' ? 'tree' : 'blob'}/main/${repoPath}${hash}`;
}

function main() {
	const site = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
	const root = path.resolve(site, '..');
	const content = path.join(site, 'src/content/docs');
	fs.mkdirSync(content, { recursive: true });
	const exists = (p) => {
		const stat = fs.statSync(path.join(root, p), { throwIfNoEntry: false });
		return stat ? (stat.isDirectory() ? 'dir' : 'file') : null;
	};
	for (const entry of fs.readdirSync(content)) {
		fs.rmSync(path.join(content, entry), { recursive: true, force: true });
	}
	const images = new Set([
		'docs/brand/icon-transparent-32.png',
		'docs/brand/avatar-night-256.png',
		'docs/brand/social-preview-1280x640.png',
		'docs/brand/lockup-transparent-dark.png',
		'docs/brand/lockup-transparent-light.png',
		'docs/brand/symbol-transparent.png',
	]);

	for (const [source, slug] of PAGES) {
		if (!slug) continue;
		const page = rewrite(fs.readFileSync(path.join(root, source), 'utf8'), source, exists, 'en');
		const out = path.join(content, `${slug}.md`);
		fs.mkdirSync(path.dirname(out), { recursive: true });
		fs.writeFileSync(out, page.text);
		page.images.forEach((i) => images.add(i));
	}

	for (const [source, slug] of RU_PAGES) {
		if (!slug) continue;
		const full = path.join(root, source);
		if (!fs.existsSync(full)) {
			throw new Error(`missing Russian translation: ${source}`);
		}
		const page = rewrite(fs.readFileSync(full, 'utf8'), source, exists, 'ru');
		const out = path.join(content, 'ru', `${slug}.md`);
		fs.mkdirSync(path.dirname(out), { recursive: true });
		fs.writeFileSync(out, page.text);
		page.images.forEach((i) => images.add(i));
	}

	const copy = (from, dir) => {
		fs.mkdirSync(dir, { recursive: true });
		fs.copyFileSync(path.join(root, from), path.join(dir, path.basename(from)));
	};
	images.forEach((i) => copy(i, path.join(site, 'public/brand')));
}

if (process.argv[1] === fileURLToPath(import.meta.url)) main();
