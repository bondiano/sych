// @ts-check
import starlight from '@astrojs/starlight';
import { defineConfig } from 'astro/config';
import { BASE, REPO, sidebar } from './pages.mjs';
import { tableCode } from './table-code.mjs';

const site = 'https://bondiano.github.io';

export default defineConfig({
	site,
	base: BASE,
	output: 'static',
	integrations: [
		{
			name: 'sych-markdown-plugins',
			hooks: {
				'astro:config:setup': ({ config }) => {
					const options = config.markdown.processor.options;
					(options.hastPlugins ??= []).push(tableCode);
				},
			},
		},
		starlight({
			title: 'Sych',
			description:
				'Deterministic code review: a Rust core collects evidence, models stay within bounds.',
			favicon: '/brand/icon-transparent-32.png',
			head: [
				{
					tag: 'link',
					attrs: {
						rel: 'icon',
						type: 'image/png',
						sizes: '32x32',
						href: `${BASE}/brand/icon-transparent-32.png`,
					},
				},
				{
					tag: 'link',
					attrs: {
						rel: 'apple-touch-icon',
						sizes: '256x256',
						href: `${BASE}/brand/avatar-night-256.png`,
					},
				},
				{
					tag: 'meta',
					attrs: {
						property: 'og:image',
						content: `${site}${BASE}/brand/social-preview-1280x640.png`,
					},
				},
				{ tag: 'meta', attrs: { property: 'og:image:type', content: 'image/png' } },
				{ tag: 'meta', attrs: { property: 'og:image:width', content: '1280' } },
				{ tag: 'meta', attrs: { property: 'og:image:height', content: '640' } },
				{
					tag: 'meta',
					attrs: {
						name: 'twitter:image',
						content: `${site}${BASE}/brand/social-preview-1280x640.png`,
					},
				},
			],
			disable404Route: true,
			defaultLocale: 'root',
			locales: {
				root: { label: 'English', lang: 'en' },
				ru: { label: 'Русский', lang: 'ru' },
			},
			sidebar,
			customCss: ['./src/styles/custom.css'],
			routeMiddleware: './src/routeData.ts',
			components: {
				Header: './src/components/Header.astro',
				PageTitle: './src/components/PageTitle.astro',
				PageFrame: './src/components/DocFrame.astro',
				Sidebar: './src/components/Sidebar.astro',
				ThemeProvider: './src/components/ThemeInit.astro',
				TableOfContents: './src/components/TableOfContents.astro',
				MobileTableOfContents: './src/components/MobileTableOfContents.astro',
			},
			social: [{ icon: 'github', label: 'GitHub', href: REPO }],
			expressiveCode: {},
		}),
	],
});
