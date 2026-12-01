// Verifies that every internal link of the built site reaches a page or static file under `/sych`,
// and every `#fragment` reaches an `id="..."` attribute on that target page.
import { readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { BASE } from '../pages.mjs';

const origin = 'http://site';

const attribute = (text) => text.replaceAll('&amp;', '&');

const targets = (html) => [
	...[...html.matchAll(/<a\b[^>]*?\bhref="([^"]*)"/g)].map((m) => attribute(m[1])),
	...[...html.matchAll(/<meta\b[^>]*?\bcontent="\d+;\s*url=([^"]*)"/g)].map((m) => attribute(m[1])),
];

const ids = (html) => new Set([...html.matchAll(/\bid="([^"]*)"/g)].map((m) => attribute(m[1])));

const decoded = (text) => {
	try {
		return decodeURIComponent(text);
	} catch {
		return text;
	}
};

export const deadLinks = (pages, files, base) => {
	const found = [];
	for (const [page, html] of pages) {
		for (const href of targets(html)) {
			const url = new URL(href, `${origin}${page}`);
			if (url.origin !== origin) continue;
			const pathname = decoded(url.pathname);
			const report = (why) => found.push(`${page}: ${href}: ${why}`);
			if (pathname !== base && !pathname.startsWith(`${base}/`)) {
				report(`outside the site's base ${base}`);
				continue;
			}
			const target = pages.has(pathname)
				? pathname
				: pages.has(`${pathname}/`)
					? `${pathname}/`
					: undefined;
			if (target === undefined) {
				if (!files.has(pathname)) report('no such page');
				continue;
			}
			const fragment = decoded(url.hash.slice(1));
			if (fragment !== '' && !ids(pages.get(target)).has(fragment)) {
				report(`no element with id "${fragment}"`);
			}
		}
	}
	return found;
};

export const site = (dist, base) => {
	const pages = new Map();
	const files = new Set();
	const walk = (dir, prefix) => {
		for (const entry of readdirSync(dir, { withFileTypes: true })) {
			const file = path.join(dir, entry.name);
			if (entry.isDirectory()) walk(file, `${prefix}/${entry.name}`);
			else if (entry.name === 'index.html') pages.set(`${prefix}/`, readFileSync(file, 'utf8'));
			else files.add(`${prefix}/${entry.name}`);
		}
	};
	walk(dist, base);
	return { pages, files };
};

if (process.argv[1] === fileURLToPath(import.meta.url)) {
	const dist = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../dist');
	const { pages, files } = site(dist, BASE);
	if (pages.size === 0) throw new Error('site/dist has no pages: build the site first');
	const found = deadLinks(pages, files, BASE);
	if (found.length > 0) {
		console.error(found.join('\n'));
		console.error(`${found.length} dead links in ${pages.size} pages`);
		process.exitCode = 1;
	}
}
