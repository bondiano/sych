import assert from 'node:assert/strict';
import { test } from 'node:test';

// Pure TOC policy mirrored in `src/widgets/toc.ts` (tested directly under `node --test`).
const activeHeading = ({ headings, line, viewportHeight, atBottom, pinned }) => {
	const first = headings[0];
	if (!first) return '';
	if (pinned !== '' && headings.some((h) => h.id === pinned)) return pinned;
	if (atBottom) {
		const visible = [...headings].reverse().find((h) => h.top < viewportHeight);
		return visible?.id ?? headings.at(-1)?.id ?? first.id;
	}
	return [...headings].reverse().find((h) => h.top <= line)?.id ?? first.id;
};

test('picks the last heading at or above the reading line, or the last visible heading at bottom', () => {
	const headings = [
		{ id: 'intro', top: -120 },
		{ id: 'config', top: 60 },
		{ id: 'tail', top: 420 },
	];
	assert.equal(
		activeHeading({ headings, line: 100, viewportHeight: 800, atBottom: false, pinned: '' }),
		'config',
	);
	assert.equal(
		activeHeading({ headings, line: 100, viewportHeight: 800, atBottom: true, pinned: '' }),
		'tail',
	);
	assert.equal(
		activeHeading({ headings, line: 100, viewportHeight: 800, atBottom: false, pinned: 'tail' }),
		'tail',
	);
});
