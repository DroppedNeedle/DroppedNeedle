import { page } from 'vitest/browser';
import { afterEach, describe, expect, it, onTestFinished } from 'vitest';
import { cleanup, render } from 'vitest-browser-svelte';

import '../../../../app.css';
import { pickSlip } from '$lib/features/discover/state/passLine.svelte';
import AfterNoSlip from './AfterNoSlip.svelte';

function showNoSlip(albumTitle: string): void {
	pickSlip.show({
		title: `Passed on ${albumTitle}.`,
		message: '',
		action: { label: 'Undo', run: () => undefined },
		choices: [
			{ label: 'Know it already', run: () => undefined },
			{ label: 'Not this artist', run: () => undefined },
			{ label: 'Not now', run: () => undefined }
		]
	});
}

function mountInReceiptSlot(widthPx: number): HTMLDivElement {
	const slot = document.createElement('div');
	slot.style.position = 'relative';
	slot.style.width = `${widthPx}px`;
	slot.style.height = '68px';
	slot.style.marginTop = '120px';
	document.body.append(slot);
	onTestFinished(() => slot.remove());
	return slot;
}

/**
 * Checks that every button sits fully inside the slip (clearing the torn right
 * edge on desktop) and that the title text does not visually overlap Undo.
 */
async function expectNothingClippedOrOverlapping(
	slipEl: HTMLElement,
	expectedButtons = 4,
	rightInset = 0
): Promise<DOMRect> {
	await document.fonts.ready;
	await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
	const slipRect = slipEl.getBoundingClientRect();
	expect(slipRect.width).toBeGreaterThan(0);

	const undo = slipEl.querySelector('button') as HTMLElement | null;
	expect(undo).not.toBeNull();
	const title = slipEl.querySelector('.dn-slip__said strong') as HTMLElement | null;
	expect(title).not.toBeNull();

	const titleRect = title!.getBoundingClientRect();
	const undoRect = undo!.getBoundingClientRect();

	// If title and Undo share a row, title's rendered box must not run under Undo.
	const sameRow =
		Math.abs(titleRect.top - undoRect.top) < Math.min(titleRect.height, undoRect.height);
	if (sameRow) {
		expect(titleRect.right).toBeLessThanOrEqual(undoRect.left + 1);
	}
	// Title itself must stay inside the slip's horizontal bounds.
	expect(titleRect.right).toBeLessThanOrEqual(slipRect.right + 1);

	const buttons = Array.from(slipEl.querySelectorAll('button'));
	expect(buttons.length).toBe(expectedButtons);
	for (const btn of buttons) {
		const r = btn.getBoundingClientRect();
		expect(r.left).toBeGreaterThanOrEqual(slipRect.left - 1);
		expect(r.right).toBeLessThanOrEqual(slipRect.right - rightInset + 1);
		expect(r.top).toBeGreaterThanOrEqual(slipRect.top - 1);
		expect(r.bottom).toBeLessThanOrEqual(slipRect.bottom + 1);
		expect(r.width).toBeGreaterThan(0);
	}
	return slipRect;
}

afterEach(() => {
	cleanup();
	pickSlip.dismiss();
});

describe('AfterNoSlip layout', () => {
	it('stays on a single receipt-height row when a short title fits at 1440px desktop width', async () => {
		await page.viewport(1440, 900);
		onTestFinished(() => page.viewport(1280, 800));
		const slot = mountInReceiptSlot(722);
		showNoSlip('Rumours');
		render(AfterNoSlip, { target: slot });

		const slip = page.getByRole('group', { name: /Passed on/ });
		await expect.element(slip).toBeVisible();
		const rect = await expectNothingClippedOrOverlapping(slip.element() as HTMLElement, 4, 8);
		expect(rect.height).toBeLessThanOrEqual(58);
	});

	it('keeps all buttons inside the slip and avoids title/Undo collision at 1440px desktop width', async () => {
		await page.viewport(1440, 900);
		onTestFinished(() => page.viewport(1280, 800));
		const slot = mountInReceiptSlot(722);
		showNoSlip("I'M DOING IT AGAIN BABY!");
		render(AfterNoSlip, { target: slot });

		const slip = page.getByRole('group', { name: /Passed on/ });
		await expect.element(slip).toBeVisible();
		await expectNothingClippedOrOverlapping(slip.element() as HTMLElement, 4, 8);
	});

	it('keeps all buttons inside the slip at 1280px laptop receipt width', async () => {
		await page.viewport(1280, 800);
		const slot = mountInReceiptSlot(578);
		showNoSlip("I'M DOING IT AGAIN BABY!");
		render(AfterNoSlip, { target: slot });

		const slip = page.getByRole('group', { name: /Passed on/ });
		await expect.element(slip).toBeVisible();
		await expectNothingClippedOrOverlapping(slip.element() as HTMLElement, 4, 8);
	});

	it('keeps all buttons inside the slip at narrow tablet receipt width (768px viewport)', async () => {
		await page.viewport(768, 900);
		onTestFinished(() => page.viewport(1280, 800));
		const slot = mountInReceiptSlot(330);
		showNoSlip('WHEN WE ALL FALL ASLEEP, WHERE DO WE GO?');
		render(AfterNoSlip, { target: slot });

		const slip = page.getByRole('group', { name: /Passed on/ });
		await expect.element(slip).toBeVisible();
		await expectNothingClippedOrOverlapping(slip.element() as HTMLElement, 4, 6);
	});

	it('keeps Undo inside the slip on follow-up message slips without choices', async () => {
		await page.viewport(1280, 800);
		const slot = mountInReceiptSlot(578);
		pickSlip.show({
			title: 'Know it already.',
			message: 'Counts in your favour: more from around here, never this one again.',
			action: { label: 'Undo', run: () => undefined }
		});
		render(AfterNoSlip, { target: slot });

		const slip = page.getByRole('group', { name: 'Know it already.' });
		await expect.element(slip).toBeVisible();
		const rect = await expectNothingClippedOrOverlapping(slip.element() as HTMLElement, 1, 8);
		expect(rect.height).toBeLessThanOrEqual(58);
	});

	it('does not clip or overlap an ultra-long album title on phone (390px viewport)', async () => {
		await page.viewport(390, 844);
		onTestFinished(() => page.viewport(1280, 800));
		const slot = mountInReceiptSlot(360);
		showNoSlip('WHEN WE ALL FALL ASLEEP, WHERE DO WE GO? (EXTENDED DELUXE EDITION)');
		render(AfterNoSlip, { target: slot });

		const slip = page.getByRole('group', { name: /Passed on/ });
		await expect.element(slip).toBeVisible();
		await expectNothingClippedOrOverlapping(slip.element() as HTMLElement, 4);
	});
});
