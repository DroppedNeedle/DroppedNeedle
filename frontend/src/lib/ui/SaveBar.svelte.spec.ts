import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { cleanup, render } from 'vitest-browser-svelte';

import '../../app.css';
import SaveBarTestHarness from './SaveBarTestHarness.svelte';

describe('SaveBar', () => {
	it('uses the warning button variant and a distinct amber sticky border when tone is warning', async () => {
		await render(SaveBarTestHarness, { dirty: true, tone: 'primary' });
		const primaryBorder = getComputedStyle(
			page.getByTestId('savebar-host').element().firstElementChild as HTMLElement
		).borderTopColor;

		cleanup();
		const onsave = vi.fn();
		await render(SaveBarTestHarness, {
			dirty: true,
			tone: 'warning',
			saveLabel: 'Review and turn on',
			onsave
		});

		const saveButton = page.getByRole('button', { name: 'Review and turn on' });
		await expect.element(saveButton).toBeEnabled();
		expect(saveButton.element().classList.contains('btn-warning')).toBe(true);

		const bar = page.getByTestId('savebar-host').element().firstElementChild as HTMLElement;
		const style = getComputedStyle(bar);
		expect(style.position).toBe('sticky');
		expect(bar.dataset.tone).toBe('warning');
		expect(style.borderTopColor).not.toBe(primaryBorder);

		await saveButton.click();
		expect(onsave).toHaveBeenCalledOnce();
	});

	it('pins only while dirty and sticky, and clears the player bar unless the pane sets its own bottom', async () => {
		await render(SaveBarTestHarness, { dirty: false });
		const cleanBar = page.getByTestId('savebar-host').element().firstElementChild as HTMLElement;
		expect(getComputedStyle(cleanBar).position).toBe('static');

		cleanup();
		await render(SaveBarTestHarness, { dirty: true, sticky: false });
		const unpinnedBar = page.getByTestId('savebar-host').element().firstElementChild as HTMLElement;
		expect(getComputedStyle(unpinnedBar).position).toBe('static');

		cleanup();
		await render(SaveBarTestHarness, { dirty: true, playerVisible: false });
		const plainBottom = parseFloat(
			getComputedStyle(page.getByTestId('savebar-host').element().firstElementChild as HTMLElement)
				.bottom
		);

		cleanup();
		await render(SaveBarTestHarness, { dirty: true, playerVisible: true });
		const abovePlayerBottom = parseFloat(
			getComputedStyle(page.getByTestId('savebar-host').element().firstElementChild as HTMLElement)
				.bottom
		);
		expect(abovePlayerBottom).toBeGreaterThan(plainBottom);

		cleanup();
		await render(SaveBarTestHarness, {
			dirty: true,
			playerVisible: true,
			customBottom: '12px'
		});
		const paneBottom = parseFloat(
			getComputedStyle(page.getByTestId('savebar-host').element().firstElementChild as HTMLElement)
				.bottom
		);
		expect(paneBottom).toBeCloseTo(12, 1);
	});
});
