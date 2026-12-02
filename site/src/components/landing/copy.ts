export const texts = (locale: string) => (en: string, russian: string): string =>
	locale === 'ru' ? russian : en;

export const inlineCode = (value: string): string =>
	value.replace(/`([^`]+)`/g, '<code>$1</code>');
