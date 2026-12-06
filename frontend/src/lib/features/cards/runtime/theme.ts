// Host theme token collection and runtime URL builder for CodeCardFrame.
// Reads the live computed custom properties from the host document/container
// so Dark, Light, Midnight, and custom skins sync cleanly into the sealed frame.

import { getApiUrl } from '$lib/api/api-utils';
import { v3 } from '$lib/api/v3/endpoint';
import type { CodeCardSurface, DnTheme, DnThemeName, DnThemeSurface } from './protocol';

export const SYNCED_CSS_TOKENS: readonly string[] = [
	'--color-base-100',
	'--color-base-200',
	'--color-base-300',
	'--color-base-content',
	'--color-primary',
	'--color-primary-content',
	'--color-secondary',
	'--color-secondary-content',
	'--color-accent',
	'--color-accent-content',
	'--color-neutral',
	'--color-neutral-content',
	'--color-info',
	'--color-info-content',
	'--color-success',
	'--color-success-content',
	'--color-warning',
	'--color-warning-content',
	'--color-error',
	'--color-error-content',
	'--dn-muted',
	'--dn-title',
	'--dn-action',
	'--dn-action-content',
	'--dn-action-edge',
	'--dn-paper',
	'--dn-paper-content',
	'--dn-paper-tile',
	'--dn-paper-tile-content',
	'--dn-paper-border',
	'--dn-paper-white',
	'--dn-paper-warning',
	'--dn-focus',
	'--dn-edge',
	'--dn-line',
	'--dn-selected',
	'--dn-sound',
	'--dn-arm',
	'--font-sans',
	'--font-display',
	'--font-mono',
	'--radius-box',
	'--radius-field',
	'--radius-selector'
];

function resolveThemeName(raw: string | null): DnThemeName {
	if (raw === 'light') return 'light';
	if (raw === 'midnight') return 'midnight';
	return 'dark';
}

function prefersReducedMotion(): boolean {
	if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return false;
	return window.matchMedia('(prefers-reduced-motion: reduce)').matches;
}

export function collectHostTheme(
	hostEl: HTMLElement | null,
	stock: CodeCardSurface
): { theme: DnTheme; tokens: Record<string, string> } {
	const root = document.documentElement;
	const sourceEl = hostEl ?? root;
	const computed = getComputedStyle(sourceEl);
	const rootComputed = sourceEl === root ? computed : getComputedStyle(root);

	const tokens: Record<string, string> = {};
	for (const name of SYNCED_CSS_TOKENS) {
		const value =
			computed.getPropertyValue(name).trim() || rootComputed.getPropertyValue(name).trim();
		if (value) {
			tokens[name] = value;
		}
	}

	// a proof sets its own theme on its subtree; Home has only the page's
	const themed = hostEl?.closest('[data-theme]') ?? root;
	const name = resolveThemeName(themed.getAttribute('data-theme'));
	const surface: DnThemeSurface = stock === 'paper' ? 'paper' : 'base';

	return {
		theme: { name, surface, reduced_motion: prefersReducedMotion() },
		tokens
	};
}

/** Absolute URL for the sealed runtime shell endpoint with base path applied. */
export function cardRuntimeUrl(): string {
	return getApiUrl(v3('/api/v3/custom-cards/runtime'));
}

export const FRAME_FAULT_NAVIGATION = 'This card tried to navigate away and was stopped.';
export const FRAME_FAULT_TIMEOUT = 'This card took too long to start.';
export const FRAME_PAUSED_CRASH = 'This card paused after an unexpected reload.';
export const FRAME_PAUSED_ALL = 'Code cards are paused for this visit.';
export const FRAME_CSP_OFF = 'Code cards are paused because Content-Security-Policy is turned off.';
