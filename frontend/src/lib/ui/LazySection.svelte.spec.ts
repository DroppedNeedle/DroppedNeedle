import { page } from 'vitest/browser';
import { createRawSnippet } from 'svelte';
import { describe, expect, it, onTestFinished, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';

import LazySection from './LazySection.svelte';

const shelf = createRawSnippet(() => ({ render: () => '<p>More by Lumen</p>' }));

const frame = () => new Promise((resolve) => requestAnimationFrame(resolve));

// Three screens of page above the section.
function pageAbove(): HTMLDivElement {
	const spacer = document.createElement('div');
	spacer.style.height = `${window.innerHeight * 3}px`;
	document.body.prepend(spacer);
	onTestFinished(() => {
		spacer.remove();
		window.scrollTo(0, 0);
	});
	return spacer;
}

describe('LazySection', () => {
	it('mounts its content once it comes within a screen of view, not before', async () => {
		const spacer = pageAbove();
		window.scrollTo(0, 0);
		const onshow = vi.fn();
		await render(LazySection, { children: shelf, onshow });
		await frame();
		await frame();

		expect(page.getByText('More by Lumen').query()).toBeNull();
		expect(onshow).not.toHaveBeenCalled();

		// Force layout so the spacer establishes scroll height before scrolling.
		void document.body.offsetHeight;
		const targetY = Math.max(1, spacer.offsetHeight - window.innerHeight * 1.5);
		// Half a screen below the bottom of the view.
		window.scrollTo({ top: targetY, behavior: 'instant' });
		await frame();
		await frame();
		expect(window.scrollY).toBeGreaterThan(0);
		// The observer reports on a later frame, which can take a while on a busy host.
		await expect.poll(() => onshow.mock.calls.length, { timeout: 5000, interval: 100 }).toBe(1);
		await expect.element(page.getByText('More by Lumen')).toBeInTheDocument();
	});

	it('uses the latest entry when IntersectionObserver delivers a batch', async () => {
		const spacer = pageAbove();
		window.scrollTo(0, 0);
		void spacer.offsetHeight;
		const RealIntersectionObserver = globalThis.IntersectionObserver;
		const disconnect = vi.fn();
		let callback: IntersectionObserverCallback | undefined;
		let observer: IntersectionObserver | undefined;
		globalThis.IntersectionObserver = class {
			constructor(cb: IntersectionObserverCallback) {
				callback = cb;
				observer = this as unknown as IntersectionObserver;
			}
			observe() {}
			disconnect = disconnect;
		} as unknown as typeof IntersectionObserver;
		onTestFinished(() => {
			globalThis.IntersectionObserver = RealIntersectionObserver;
		});

		const entry = (isIntersecting: boolean, top: number) =>
			({ isIntersecting, boundingClientRect: { top } }) as IntersectionObserverEntry;
		const onshow = vi.fn();
		await render(LazySection, { children: shelf, onshow });
		await frame();
		expect(callback).toBeDefined();
		expect(observer).toBeDefined();

		callback?.([entry(true, 400), entry(false, 2000)], observer as IntersectionObserver);
		await frame();
		expect(onshow).not.toHaveBeenCalled();
		expect(page.getByText('More by Lumen').query()).toBeNull();
		expect(disconnect).not.toHaveBeenCalled();

		callback?.([entry(false, 2000), entry(true, 400)], observer as IntersectionObserver);
		expect(onshow).toHaveBeenCalledTimes(1);
		expect(disconnect).toHaveBeenCalledTimes(1);
		await expect.element(page.getByText('More by Lumen')).toBeInTheDocument();
	});
});
