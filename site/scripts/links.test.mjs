import assert from 'node:assert/strict';
import { test } from 'node:test';
import { deadLinks } from './links.mjs';

test('checks pages, static files, Cyrillic fragments, and base-path escapes', () => {
	const pages = new Map([
		[
			'/sych/',
			'<a href="/sych/install/#manual">ok</a><a href="/sych/ru/install/#%D1%80%D1%83%D1%87%D0%BD%D0%B0%D1%8F">ru</a><a href="/sych/install.sh">sh</a><a href="/outside">bad-base</a><a href="/sych/missing/">missing</a><a href="/sych/install/#nope">bad-frag</a>',
		],
		['/sych/install/', '<h2 id="manual">Manual</h2>'],
		['/sych/ru/install/', '<h2 id="ручная">Ручная</h2>'],
	]);
	const files = new Set(['/sych/install.sh']);
	assert.deepEqual(deadLinks(pages, files, '/sych'), [
		"/sych/: /outside: outside the site's base /sych",
		'/sych/: /sych/missing/: no such page',
		'/sych/: /sych/install/#nope: no element with id "nope"',
	]);
});
