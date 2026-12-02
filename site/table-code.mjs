// A short piece of inline code in a table cell, such as `--diff-base` or `MIG-COMPAT`, should not
// break at its hyphens when the table narrows; a long command line still has to wrap.
const LIMIT = 40;

const text = (node) =>
	node.type === 'text' ? node.value : (node.children ?? []).map(text).join('');

const marked = (node) => {
	if (node.type !== 'element') return node;
	if (node.tagName === 'code' && text(node).length <= LIMIT) {
		const names = node.properties?.className ?? [];
		return {
			...node,
			properties: { ...node.properties, className: [...[names].flat(), 'nowrap'] },
		};
	}
	return { ...node, children: node.children.map(marked) };
};

export const tableCode = {
	name: 'table-code',
	element: { filter: ['td', 'th'], visit: (node) => marked(node) },
};
