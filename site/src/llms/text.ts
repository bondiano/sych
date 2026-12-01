/** Documentation endpoints for language models (`llmstxt.org`): `llms.txt` index and `llms-full.txt` bundle. */

export interface Page {
	readonly slug: string;
	readonly title: string;
	readonly description?: string;
	readonly body?: string;
}

export interface Group {
	readonly label: string;
	readonly pages: ReadonlyArray<readonly [string, string]>;
}

const summary = `# Sych

> Deterministic code review: a Rust core decides what must be checked, collects evidence, and computes the verdict; models only propose hypotheses and assessments inside fixed budgets.

Every finding cites exact code on a pinned Git snapshot, and every unverified obligation or skipped check is reported as \`UNKNOWN\` instead of silence. Sych runs locally as a single \`sych\` CLI binary (including against GitHub pull requests without a GitHub App) and as a self-hosted GitHub App server with a \`/v1\` HTTP API and dashboard.`;

export const index = (
	groups: ReadonlyArray<Group>,
	pages: ReadonlyMap<string, Page>,
	url: (path: string) => string,
): string => {
	const parts = groups.map((group) => {
		const links = group.pages.flatMap(([, slug]) => {
			const page = pages.get(slug);
			if (page === undefined) return [];
			return [
				`- [${page.title}](${url(`${slug}/`)})${page.description ? `: ${page.description}` : ''}`,
			];
		});
		return `## ${group.label}\n\n${links.join('\n')}`;
	});
	return `${summary}\n\n${parts.join('\n\n')}\n\n## Optional\n\n- [Complete documentation bundle](${url('llms-full.txt')}): every English guide in sidebar order as one plain-text document\n`;
};

export const full = (
	groups: ReadonlyArray<Group>,
	pages: ReadonlyMap<string, Page>,
): string => {
	const sections = groups.map((group) => {
		const docs = group.pages.flatMap(([, slug]) => {
			const page = pages.get(slug);
			if (page === undefined) return [];
			return [`### ${page.title}\n\n${(page.body ?? '').trim()}`];
		});
		return `## ${group.label}\n\n${docs.join('\n\n---\n\n')}`;
	});
	return `${summary}\n\n${sections.join('\n\n')}\n`;
};
