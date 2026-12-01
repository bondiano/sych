// Shiki code themes tuned for Sych's Bone (#F6F4EE / #FFFFFF) and Night/Graphite (#0B1016 / #101923) surfaces.

const theme = ({ name, type, fg, bg, comment, keyword, string, number, operator, fnName, fails }) => ({
	name,
	type,
	colors: { 'editor.foreground': fg, 'editor.background': bg },
	fg,
	bg,
	settings: [
		{ settings: { foreground: fg, background: bg } },
		{ scope: 'meta.embedded', settings: { foreground: fg } },
		{ scope: ['comment', 'punctuation.definition.comment'], settings: { foreground: comment } },
		{
			scope: ['keyword', 'storage', 'keyword.other', 'keyword.control'],
			settings: { foreground: keyword },
		},
		{ scope: ['string', 'constant.character'], settings: { foreground: string } },
		{ scope: ['constant.numeric', 'constant.language'], settings: { foreground: number } },
		{ scope: ['keyword.operator', 'punctuation'], settings: { foreground: operator } },
		{
			scope: ['entity.name.function', 'entity.name.tag', 'support.type.property-name'],
			settings: { foreground: fnName, fontStyle: 'bold' },
		},
		{ scope: ['invalid'], settings: { foreground: fails } },
	],
});

export const sychLight = theme({
	name: 'sych-bone-light',
	type: 'light',
	fg: '#0b1016',
	bg: '#ffffff',
	comment: '#525d6b',
	keyword: '#b84800',
	string: '#0b7447',
	number: '#8a5800',
	operator: '#36414f',
	fnName: '#0b1016',
	fails: '#c8283f',
});

export const sychDark = theme({
	name: 'sych-graphite-dark',
	type: 'dark',
	fg: '#f6f4ee',
	bg: '#101923',
	comment: '#9ca3af',
	keyword: '#ff8b3d',
	string: '#34d399',
	number: '#ffc83d',
	operator: '#c2c8d1',
	fnName: '#f6f4ee',
	fails: '#ff7a8c',
});
