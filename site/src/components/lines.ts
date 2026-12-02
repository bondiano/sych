// Each top-level section of the documentation is a line of its own colour, in sidebar order.
export const lineColours = ['rust', 'amber', 'cobalt', 'green', 'coral'] as const;

export const lineOf = (index: number): string => {
	const name = lineColours[index % lineColours.length];
	return `--line: var(--sych-line-${name}-rail, var(--sych-line-${name}))`;
};

interface Entry {
	isCurrent?: boolean;
	entries?: Entry[];
}

export const holdsCurrent = (entry: Entry): boolean =>
	entry.isCurrent === true || (entry.entries ?? []).some(holdsCurrent);
