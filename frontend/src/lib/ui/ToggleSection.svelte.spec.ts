import { tick } from 'svelte';
import { page, userEvent } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import { render } from 'vitest-browser-svelte';

import '../../app.css';
import ToggleSectionTestHarness from './ToggleSectionTestHarness.svelte';

function toggleElement(): HTMLInputElement {
	return page.getByRole('switch', { name: 'Nightly scan' }).element() as HTMLInputElement;
}

function bodyOf(toggle: HTMLInputElement): HTMLElement {
	const body = document.getElementById(toggle.getAttribute('aria-controls') ?? '');
	if (!body) throw new Error('The section body is not mounted');
	return body;
}

describe('ToggleSection', () => {
	it('mounts the body only while on and keeps focus on the switch', async () => {
		await render(ToggleSectionTestHarness);

		const toggle = page.getByRole('switch', { name: 'Nightly scan' });
		await expect.element(toggle).not.toBeChecked();
		await expect.element(page.getByRole('textbox', { name: 'Scan time' })).not.toBeInTheDocument();

		(toggle.element() as HTMLElement).focus();
		await userEvent.keyboard(' ');

		await expect.element(toggle).toBeChecked();
		await expect.element(page.getByRole('textbox', { name: 'Scan time' })).toBeVisible();
		await expect.element(toggle).toHaveFocus();
		await expect.element(page.getByTestId('changes')).toHaveTextContent('1');

		await userEvent.keyboard(' ');
		await expect.element(toggle).not.toBeChecked();
		await expect.element(page.getByRole('textbox', { name: 'Scan time' })).not.toBeInTheDocument();
		await expect.element(toggle).toHaveFocus();
	});

	it('is a switch named by a heading, described by its status line, controlling the body only while open', async () => {
		await render(ToggleSectionTestHarness);

		const toggle = page.getByRole('switch', { name: 'Nightly scan' });
		const element = toggle.element();
		expect(element.hasAttribute('aria-expanded')).toBe(false);
		expect(element.hasAttribute('aria-controls')).toBe(false);
		await expect
			.element(page.getByRole('heading', { name: 'Nightly scan', level: 3 }))
			.toBeVisible();

		const describedBy = element.getAttribute('aria-describedby') ?? '';
		expect(document.getElementById(describedBy)?.textContent).toBe('Off. Scans run when you ask.');

		await toggle.click();
		const controls = element.getAttribute('aria-controls');
		expect(controls).toBeTruthy();
		const body = document.getElementById(controls ?? '');
		expect(body?.getAttribute('role')).toBe('group');
		expect(body?.querySelector('input')).not.toBeNull();
		expect(document.getElementById(describedBy)?.textContent).toBe('Every night at 02:00');

		await toggle.click();
		expect(element.hasAttribute('aria-controls')).toBe(false);
	});

	it('shows a server refusal in the header while off, without opening the section', async () => {
		await render(ToggleSectionTestHarness, { error: "Scan time isn't valid" });

		await expect.element(page.getByRole('alert')).toHaveTextContent("Scan time isn't valid");
		const toggle = page.getByRole('switch', { name: 'Nightly scan' });
		await expect.element(toggle).not.toBeChecked();
		await expect.element(page.getByRole('textbox', { name: 'Scan time' })).not.toBeInTheDocument();
		expect(toggle.element().getAttribute('aria-describedby')).toContain(
			page.getByRole('alert').element().id
		);
	});

	it('disables the switch and shows the reason in place of the summary', async () => {
		await render(ToggleSectionTestHarness, {
			disabled: true,
			disabledReason: 'Turn on a folder above first.'
		});

		await expect.element(page.getByRole('switch', { name: 'Nightly scan' })).toBeDisabled();
		await expect.element(page.getByText('Turn on a folder above first.')).toBeVisible();
		await expect.element(page.getByText('Off. Scans run when you ask.')).not.toBeInTheDocument();
	});

	it('keeps the fix link in view however long the reason runs', async () => {
		await render(ToggleSectionTestHarness, {
			disabled: true,
			disabledReason: 'Connect a media server before this can refresh any of its libraries',
			fix: { label: 'Settings', href: '/settings?tab=jellyfin' }
		});

		const link = page.getByRole('link', { name: 'Settings' });
		await expect.element(link).toHaveAttribute('href', '/settings?tab=jellyfin');
		const linkBox = link.element().getBoundingClientRect();
		const lineBox = link.element().closest('p')!.getBoundingClientRect();
		expect(linkBox.width).toBeGreaterThan(0);
		expect(linkBox.right).toBeLessThanOrEqual(lineBox.right);
	});

	it('slides the body in when turned on, but not when it loads on', async () => {
		await render(ToggleSectionTestHarness, { initialChecked: true });

		const toggle = toggleElement();
		expect(bodyOf(toggle).getAnimations()).toHaveLength(0);

		toggle.click();
		await expect.element(page.getByRole('textbox', { name: 'Scan time' })).not.toBeInTheDocument();
		expect(toggle.hasAttribute('aria-controls')).toBe(false);

		toggle.click();
		await tick();
		const body = bodyOf(toggle);
		await new Promise<void>((resolve) =>
			body.addEventListener('introstart', () => resolve(), { once: true })
		);
		await Promise.resolve();
		expect(body.getAnimations().length).toBeGreaterThan(0);
	});

	it("keeps the caller's draft through off and back on", async () => {
		await render(ToggleSectionTestHarness, { initialChecked: true });

		const toggle = page.getByRole('switch', { name: 'Nightly scan' });
		const field = page.getByRole('textbox', { name: 'Scan time' });
		await expect.element(field).toBeVisible();
		await expect.element(toggle).toBeChecked();

		await field.fill('03:30');
		await toggle.click();
		await expect.element(field).not.toBeInTheDocument();
		await toggle.click();

		await expect.element(page.getByRole('textbox', { name: 'Scan time' })).toHaveValue('03:30');
		await expect.element(page.getByText('Every night at 03:30')).toBeVisible();
	});
});
