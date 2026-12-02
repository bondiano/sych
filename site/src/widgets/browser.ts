// Browser bindings: theme toggle, search `<dialog>`, Pagefind client (`noWorker: true`), and copy buttons.

export const isRussian = (): boolean => document.documentElement.lang === 'ru';

export const localePrefix = (ru: boolean): string =>
	`${import.meta.env.BASE_URL.replace(/\/$/, '')}${ru ? '/ru' : ''}`;

const remember = (key: string, value: string): void => {
	try {
		localStorage.setItem(key, value);
	} catch {
		/* Private browsing may disable preference storage. */
	}
};

export const toggleTheme = (): void => {
	const next = document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark';
	document.documentElement.dataset.theme = next;
	remember('starlight-theme', next);
};

export const openSearch = (): void => {
	const dialog = document.querySelector<HTMLDialogElement>('#sych-search-dialog');
	if (!dialog || dialog.open) return;
	dialog.showModal();
	dialog.querySelector<HTMLInputElement>('input')?.focus();
};

export const closeSearch = (): void => {
	document.querySelector<HTMLDialogElement>('#sych-search-dialog')?.close();
};

export const copyText = (source: string): Promise<void> => navigator.clipboard.writeText(source);

interface SearchData {
	meta: { title?: string };
	excerpt: string;
	url: string;
}

interface SearchIndex {
	search(query: string): Promise<{ results: Array<{ data(): Promise<SearchData> }> }>;
}

interface SearchModule {
	createInstance(settings: { noWorker: boolean }): SearchIndex;
}

export interface Part {
	text: string;
	hit: boolean;
}

let index: Promise<SearchIndex> | undefined;

const excerptParts = (html: string): Part[] =>
	[...new DOMParser().parseFromString(html, 'text/html').body.childNodes]
		.map((node) => ({
			text: node.textContent ?? '',
			hit: node.nodeName === 'MARK',
		}))
		.filter((part) => part.text !== '');

const titleParts = (title: string, query: string): Part[] => {
	const words = query
		.toLowerCase()
		.split(/\s+/)
		.filter((word) => word.length > 1);
	const lower = title.toLowerCase();
	const parts: Part[] = [];
	let from = 0;
	while (from < title.length) {
		const found = words
			.map((word) => ({ at: lower.indexOf(word, from), length: word.length }))
			.filter((match) => match.at >= 0)
			.sort((a, b) => a.at - b.at || b.length - a.length)[0];
		if (found === undefined) break;
		if (found.at > from) parts.push({ text: title.slice(from, found.at), hit: false });
		parts.push({ text: title.slice(found.at, found.at + found.length), hit: true });
		from = found.at + found.length;
	}
	if (from < title.length) parts.push({ text: title.slice(from), hit: false });
	return parts;
};

export const search = async (query: string) => {
	const path = `${import.meta.env.BASE_URL.replace(/\/$/, '')}/pagefind/pagefind.js`;
	const pagefind = await (index ??= import(/* @vite-ignore */ path)
		.then((module: SearchModule) => module.createInstance({ noWorker: true }))
		.catch((error: unknown) => {
			index = undefined;
			throw error;
		}));
	const results = await pagefind.search(query);
	return Promise.all(
		results.results.slice(0, 12).map(async (hit) => {
			const data = await hit.data();
			return {
				title: titleParts(data.meta.title ?? data.url, query),
				excerpt: excerptParts(data.excerpt),
				url: data.url,
			};
		}),
	);
};

export const renderParts = (container: HTMLElement, parts: ReadonlyArray<Part>): void => {
	container.textContent = '';
	for (const part of parts) {
		if (part.hit) {
			const mark = document.createElement('mark');
			mark.className = 'search-hit';
			mark.textContent = part.text;
			container.append(mark);
		} else {
			container.append(document.createTextNode(part.text));
		}
	}
};
