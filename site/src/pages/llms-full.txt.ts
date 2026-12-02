import type { APIRoute } from 'astro';
import { getCollection } from 'astro:content';
import { GROUPS } from '../../pages.mjs';
import { full, type Page } from '../llms/text.ts';

export const GET: APIRoute = async () => {
	const pages = new Map<string, Page>(
		(await getCollection('docs'))
			.filter((entry) => !entry.id.startsWith('ru/'))
			.map((entry) => [
				entry.id,
				{ slug: entry.id, title: entry.data.title, body: entry.body ?? '' },
			]),
	);
	return new Response(full(GROUPS, pages), {
		headers: { 'Content-Type': 'text/plain; charset=utf-8' },
	});
};
