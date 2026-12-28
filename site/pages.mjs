// The published pages: one list for the sync script, the bilingual sidebar, and the landing depot.
export const REPO = 'https://github.com/bondiano/sych';
export const BASE = '/sych';

export const GROUPS = [
	{
		label: 'Start',
		ru: 'Начало работы',
		blurb: {
			en: 'Install Sych in one prompt or from a release archive, and run a local review.',
			ru: 'Установите Sych одним промптом или из архива релиза и запустите локальное ревью.',
		},
		pages: [
			['docs/INSTALL.md', 'install'],
			['docs/LOCAL_REVIEW.md', 'local-review'],
		],
	},
	{
		label: 'Configure',
		ru: 'Настройка',
		blurb: {
			en: 'sych.yaml, .sych/ rule packs, model providers, budgets, and deployment models.',
			ru: 'Файлы sych.yaml и .sych/*, провайдеры моделей, бюджеты и модель выкладки.',
		},
		pages: [
			['docs/CONFIG.md', 'config'],
			['docs/MODELS.md', 'models'],
			['docs/DEPLOYMENT.md', 'deployment'],
		],
	},
	{
		label: 'Run a server',
		ru: 'Сервер',
		blurb: {
			en: 'Self-host the GitHub App: webhooks, durable scheduler, /v1 API, dashboard, and storage.',
			ru: 'Собственный сервер GitHub App: вебхуки, планировщик, API /v1, веб-панель и хранилище.',
		},
		pages: [
			['docs/SERVER.md', 'server'],
			['docs/STORAGE.md', 'storage'],
			['docs/RUNTIME_WORKERS.md', 'runtime-workers'],
		],
	},
	{
		label: 'How it works',
		ru: 'Устройство',
		blurb: {
			en: 'Assessment, discovery, verifier, pinned LSPs and linters, architecture, and schema checks.',
			ru: 'Проходы моделей, закрепленные LSP и линтеры, проверка архитектуры и схемы БД.',
		},
		pages: [
			['docs/ANALYSIS.md', 'analysis'],
			['docs/SEMANTIC.md', 'semantic'],
			['docs/ARCHITECTURE.md', 'architecture'],
			['docs/DB_SCHEMA.md', 'db-schema'],
		],
	},
	{
		label: 'Reference',
		ru: 'Справочник',
		blurb: {
			en: 'Changelog, architecture decision records, brand assets, and JSON Schemas.',
			ru: 'История изменений, архитектурные решения (ADR), материалы бренда и JSON Schema.',
		},
		pages: [
			['CHANGELOG.md', 'changelog'],
			['docs/adr/0001-execution-outcome-values.md', 'adr/0001-execution-outcome-values'],
			['docs/adr/0002-evidence-over-voting-aggregation.md', 'adr/0002-evidence-over-voting-aggregation'],
			['docs/adr/0003-deployment-and-observability-context.md', 'adr/0003-deployment-and-observability-context'],
			['docs/adr/0004-ci-evidence-normalization-and-reuse.md', 'adr/0004-ci-evidence-normalization-and-reuse'],
			['docs/adr/0005-business-invariant-review-and-focused-verification.md', 'adr/0005-business-invariant-review-and-focused-verification'],
			['docs/brand/README.md', 'brand'],
		],
	},
];

// Repository path -> site slug; the docs index maps to the locale home page.
export const PAGES = new Map([['docs/README.md', ''], ...GROUPS.flatMap((g) => g.pages)]);

// Russian repository path (`docs/ru/...`) -> site slug without the `ru/` prefix.
export const RU_PAGES = new Map(
	[...PAGES.entries()].map(([source, slug]) => [
		source.startsWith('docs/') ? source.replace(/^docs\//, 'docs/ru/') : `docs/ru/${source}`,
		slug,
	]),
);

export const sidebar = GROUPS.map((group) => ({
	label: group.label,
	translations: { ru: group.ru },
	items: [
		...group.pages.map(([, slug]) => ({ slug })),
		...(group.label === 'Reference'
			? [
					{
						label: 'JSON Schemas',
						translations: { ru: 'JSON Schema и OpenAPI' },
						link: `${REPO}/tree/main/schemas`,
					},
				]
			: []),
	],
}));
