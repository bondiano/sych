// Active-heading policy and DOM scroll/anchor bindings for Sych's table of contents.

export interface Heading {
	readonly id: string;
	readonly top: number;
}

export interface Snapshot {
	readonly headings: ReadonlyArray<Heading>;
	readonly line: number;
	readonly viewportHeight: number;
	readonly atBottom: boolean;
	readonly pinned: string;
}

export interface PinCheck {
	readonly jumping: boolean;
	readonly pinnedY: number;
	readonly scrollY: number;
}

export const MARGIN = 24;
const JUMP_SETTLE_MS = 80;
const EDGE_PADDING_PX = 16;

const lastMatching = (
	headings: ReadonlyArray<Heading>,
	predicate: (heading: Heading) => boolean,
): string | undefined => {
	let found: string | undefined;
	for (const heading of headings) {
		if (predicate(heading)) found = heading.id;
	}
	return found;
};

export const releasePin = (check: PinCheck): boolean =>
	!check.jumping && Math.abs(check.scrollY - check.pinnedY) > 2;

export const activeHeading = (snapshot: Snapshot): string => {
	const first = snapshot.headings[0];
	if (!first) return '';
	if (snapshot.pinned !== '' && snapshot.headings.some((h) => h.id === snapshot.pinned)) {
		return snapshot.pinned;
	}
	if (snapshot.atBottom) {
		const visible = lastMatching(snapshot.headings, (h) => h.top < snapshot.viewportHeight);
		return visible ?? snapshot.headings[snapshot.headings.length - 1]?.id ?? first.id;
	}
	return lastMatching(snapshot.headings, (h) => h.top <= snapshot.line) ?? first.id;
};

export const settlePin = (snapshot: Snapshot): string => {
	const reading = activeHeading({ ...snapshot, pinned: '' });
	const visibleAtBottom =
		snapshot.atBottom &&
		snapshot.headings.some(
			(h) => h.id === snapshot.pinned && h.top >= 0 && h.top < snapshot.viewportHeight,
		);
	return snapshot.pinned === reading || visibleAtBottom ? snapshot.pinned : '';
};

const slugOf = (href: string | null): string => {
	if (href === null || !href.startsWith('#')) return '';
	const raw = href.slice(1);
	try {
		return decodeURIComponent(raw);
	} catch {
		return raw;
	}
};

const topLevelSlugOf = (link: HTMLAnchorElement): string => {
	const topAnchor = link
		.closest('.sych-toc > .sych-toc-list > li')
		?.querySelector<HTMLAnchorElement>(":scope > a[href^='#']");
	return slugOf((topAnchor ?? link).getAttribute('href'));
};

export const watchToc = (): void => {
	const desktopToc = document.querySelector<HTMLElement>('.sych-toc');
	const mobileToc = document.querySelector<HTMLElement>('.sych-mobile-toc');
	const desktopLinks = [...(desktopToc?.querySelectorAll<HTMLAnchorElement>("a[href^='#']") ?? [])];
	const mobileLinks = [...(mobileToc?.querySelectorAll<HTMLAnchorElement>("a[href^='#']") ?? [])];
	if (desktopLinks.length === 0 && mobileLinks.length === 0) return;

	const sourceLinks = desktopLinks.length > 0 ? desktopLinks : mobileLinks;
	const topParent = new Map<string, string>();
	const targets: Array<{ readonly id: string; readonly element: HTMLElement }> = [];
	const seen = new Set<string>();
	for (const link of sourceLinks) {
		const slug = slugOf(link.getAttribute('href'));
		if (slug === '' || seen.has(slug)) continue;
		const element = document.getElementById(slug);
		if (element === null) continue;
		seen.add(slug);
		topParent.set(slug, desktopLinks.length > 0 ? topLevelSlugOf(link) : slug);
		targets.push({ id: slug, element });
	}
	if (targets.length === 0) return;

	const mobileSlugs = new Set(mobileLinks.map((link) => slugOf(link.getAttribute('href'))));
	const sidebar = desktopToc?.closest<HTMLElement>('.right-sidebar') ?? null;
	let hoveringDesktop = false;
	let hoveringMobile = false;
	let active = '';
	let pinned = '';
	let pinnedY = 0;
	let jumping = false;
	let jumpTimer: ReturnType<typeof setTimeout> | undefined;
	let frame = 0;

	const revealDesktop = (link: HTMLAnchorElement): void => {
		if (hoveringDesktop || sidebar === null || sidebar.clientHeight === 0) return;
		const sidebarBox = sidebar.getBoundingClientRect();
		const linkBox = link.getBoundingClientRect();
		const headerOffset = Number.parseFloat(getComputedStyle(sidebar).paddingTop) || 60;
		const topEdge = sidebarBox.top + headerOffset + EDGE_PADDING_PX;
		const bottomEdge = sidebarBox.bottom - EDGE_PADDING_PX;
		if (linkBox.top < topEdge) sidebar.scrollTop -= topEdge - linkBox.top;
		else if (linkBox.bottom > bottomEdge) sidebar.scrollTop += linkBox.bottom - bottomEdge;
	};

	const revealMobile = (link: HTMLAnchorElement): void => {
		if (hoveringMobile || mobileToc === null || mobileToc.clientWidth === 0) return;
		const barBox = mobileToc.getBoundingClientRect();
		const linkBox = link.getBoundingClientRect();
		const leftEdge = barBox.left + EDGE_PADDING_PX;
		const rightEdge = barBox.right - EDGE_PADDING_PX;
		if (linkBox.left < leftEdge) mobileToc.scrollLeft -= leftEdge - linkBox.left;
		else if (linkBox.right > rightEdge) mobileToc.scrollLeft += linkBox.right - rightEdge;
	};

	const setActive = (slug: string): void => {
		const changed = slug !== active;
		active = slug;
		for (const link of desktopLinks) {
			if (slugOf(link.getAttribute('href')) === slug) {
				link.setAttribute('aria-current', 'true');
				if (changed) revealDesktop(link);
			} else {
				link.removeAttribute('aria-current');
			}
		}
		const mobileSlug = mobileSlugs.has(slug) ? slug : (topParent.get(slug) ?? slug);
		for (const link of mobileLinks) {
			if (slugOf(link.getAttribute('href')) === mobileSlug) {
				link.setAttribute('aria-current', 'true');
				if (changed) revealMobile(link);
			} else {
				link.removeAttribute('aria-current');
			}
		}
	};

	const readLine = (): number => {
		const padding = Number.parseFloat(getComputedStyle(document.documentElement).scrollPaddingTop);
		return Math.round((Number.isFinite(padding) ? padding : 84) + MARGIN);
	};

	const snapshot = (): Snapshot => {
		const scrollY = Math.round(window.scrollY);
		const viewportHeight = Math.round(window.innerHeight);
		const scrollHeight = Math.round(document.documentElement.scrollHeight);
		return {
			headings: targets.map(({ id, element }) => ({
				id,
				top: Math.round(element.getBoundingClientRect().top),
			})),
			line: readLine(),
			viewportHeight,
			atBottom: scrollY > 0 && scrollY + viewportHeight >= scrollHeight - 2,
			pinned,
		};
	};

	const update = (): void => {
		frame = 0;
		const slug = activeHeading(snapshot());
		if (slug !== '') setActive(slug);
	};

	const finishJump = (): void => {
		jumping = false;
		pinnedY = Math.round(window.scrollY);
		clearTimeout(jumpTimer);
		pinned = settlePin(snapshot());
		if (frame === 0) frame = requestAnimationFrame(update);
	};

	const pinSlug = (slug: string): void => {
		if (slug === '' || !seen.has(slug)) return;
		pinned = slug;
		pinnedY = Math.round(window.scrollY);
		jumping = true;
		clearTimeout(jumpTimer);
		jumpTimer = setTimeout(finishJump, JUMP_SETTLE_MS);
		setActive(slug);
	};

	const onScroll = (): void => {
		const scrollY = Math.round(window.scrollY);
		if (jumping) {
			pinnedY = scrollY;
			clearTimeout(jumpTimer);
			jumpTimer = setTimeout(finishJump, JUMP_SETTLE_MS);
		} else if (pinned !== '' && releasePin({ jumping, pinnedY, scrollY })) {
			pinned = '';
		}
		if (frame === 0) frame = requestAnimationFrame(update);
	};

	const schedule = (): void => {
		if (frame === 0) frame = requestAnimationFrame(update);
	};

	if (sidebar !== null) {
		sidebar.addEventListener('pointerenter', () => {
			hoveringDesktop = true;
		});
		sidebar.addEventListener('pointerleave', () => {
			hoveringDesktop = false;
		});
	}
	if (mobileToc !== null) {
		mobileToc.addEventListener('pointerenter', () => {
			hoveringMobile = true;
		});
		mobileToc.addEventListener('pointerleave', () => {
			hoveringMobile = false;
		});
		const fade = (): void => {
			mobileToc.toggleAttribute(
				'data-more',
				mobileToc.scrollLeft + mobileToc.clientWidth < mobileToc.scrollWidth - 1,
			);
		};
		mobileToc.addEventListener('scroll', fade, { passive: true });
		addEventListener('resize', fade, { passive: true });
		fade();
	}
	for (const link of [...desktopLinks, ...mobileLinks]) {
		link.addEventListener('click', () => pinSlug(slugOf(link.getAttribute('href'))));
	}
	addEventListener('hashchange', () => pinSlug(slugOf(location.hash)));
	addEventListener('scroll', onScroll, { passive: true });
	addEventListener('scrollend', finishJump, { passive: true });
	addEventListener('resize', schedule, { passive: true });

	const initialHash = slugOf(location.hash);
	if (initialHash !== '' && seen.has(initialHash)) pinSlug(initialHash);
	update();
};
