import { sychDark, sychLight } from './src/styles/code-themes.mjs';

export default {
	themes: [sychDark, sychLight],
	useStarlightUiThemeColors: false,
	frames: { showCopyToClipboardButton: false },
	styleOverrides: {
		borderRadius: '0',
		borderColor: 'var(--sl-color-hairline)',
		codeFontFamily: 'var(--sl-font-mono)',
		uiFontFamily: 'var(--sl-font)',
		codeLineHeight: '1.6',
		frames: { frameBoxShadowCssValue: 'none' },
	},
};
