import { page, userEvent } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import { render } from 'vitest-browser-svelte';

import '../../app.css';
import ToggleRowTestHarness from './ToggleRowTestHarness.svelte';

describe('ToggleRow', () => {
	it('collapses an empty multi-branch control, puts it after the switch in Tab order, and keeps switch alignment and state stable', async () => {
		await render(ToggleRowTestHarness, { reserveControl: false });

		const toggle = page.getByRole('checkbox', { name: 'Write metadata tags' });
		const host = page.getByTestId('toggle-host').element();
		const controlSlot = host.firstElementChild?.lastElementChild as HTMLElement;
		const beforeX = toggle.element().getBoundingClientRect().x;

		expect(getComputedStyle(controlSlot).display).toBe('none');
		await expect
			.element(page.getByRole('combobox', { name: 'Tag policy' }))
			.not.toBeInTheDocument();

		await toggle.click();

		const select = page.getByRole('combobox', { name: 'Tag policy' });
		await expect.element(select).toBeVisible();
		expect(getComputedStyle(controlSlot).display).not.toBe('none');
		expect(toggle.element().getBoundingClientRect().x).toBeCloseTo(beforeX, 1);

		(toggle.element() as HTMLElement).focus();
		await userEvent.keyboard('{Tab}');
		await expect.element(select).toHaveFocus();

		await select.selectOptions('never');
		await expect.element(select).toHaveValue('never');
		await expect.element(toggle).toBeChecked();
	});

	it('reserves the control height when reserveControl is set so rows below stay still', async () => {
		await render(ToggleRowTestHarness, { reserveControl: true });

		const toggle = page.getByRole('checkbox', { name: 'Write metadata tags' });
		const nextRow = page.getByTestId('following-row');
		const beforeTop = nextRow.element().getBoundingClientRect().top;
		const beforeX = toggle.element().getBoundingClientRect().x;

		await toggle.click();

		await expect.element(page.getByRole('combobox', { name: 'Tag policy' })).toBeVisible();
		expect(toggle.element().getBoundingClientRect().x).toBeCloseTo(beforeX, 1);
		expect(nextRow.element().getBoundingClientRect().top).toBeCloseTo(beforeTop, 1);
	});
});
