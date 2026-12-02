import { defineRouteMiddleware } from '@astrojs/starlight/route-data';

const plain = (text: string): string => text.replaceAll('`', '');

const META_TEXT_PROPS = new Set(['og:title', 'og:description', 'twitter:title', 'twitter:description']);
const META_TEXT_NAMES = new Set(['description', 'twitter:title', 'twitter:description']);

export const onRequest = defineRouteMiddleware(({ locals }) => {
	const route = locals.starlightRoute;
	route.head = route.head.map((entry) => {
		if (entry.tag === 'title' && entry.content !== undefined) {
			return { ...entry, content: plain(entry.content) };
		}
		if (entry.tag === 'meta' && typeof entry.attrs?.content === 'string') {
			const prop = typeof entry.attrs.property === 'string' ? entry.attrs.property : '';
			const name = typeof entry.attrs.name === 'string' ? entry.attrs.name : '';
			if (META_TEXT_PROPS.has(prop) || META_TEXT_NAMES.has(name)) {
				return { ...entry, attrs: { ...entry.attrs, content: plain(entry.attrs.content) } };
			}
		}
		return entry;
	});
	for (const link of [route.pagination.prev, route.pagination.next]) {
		if (link !== undefined) link.label = plain(link.label);
	}
});
