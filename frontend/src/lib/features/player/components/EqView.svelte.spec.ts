import { page } from 'vitest/browser';
import '../../../../app.css';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { renderWithQuery } from '$lib/test/render';
import { eqStore } from '$lib/features/player/state/eq.svelte';
import { autoEqStore } from '$lib/features/player/state/autoEq.svelte';
import { gearProfilesStore } from '$lib/features/player/state/gearProfiles.svelte';
import { EQ_PRESETS } from '$lib/features/player/state/eqPresets';
import EqView from './EqView.svelte';

function resetEq() {
	eqStore.resetToFlat();
	if (eqStore.enabled) eqStore.toggleEq();
	autoEqStore.clear();
	autoEqStore.setTilt(0, 0);
	autoEqStore.setHeadroomTrimDb(0);
	gearProfilesStore.setDspBypass(false);
	authStore.clear();
}

beforeEach(() => {
	resetEq();
});

afterEach(() => {
	resetEq();
});

describe('EqView responsive container layout', () => {
	it('renders the zero-overflow horizontal band fader list inside a 320px/390px container and updates gains and presets live', async () => {
		await page.viewport(320, 844);
		await renderWithQuery(EqView, {});

		const enableSwitch = page.getByRole('checkbox', { name: 'Enable equalizer' });
		await enableSwitch.click();
		await expect.element(enableSwitch).toBeChecked();

		// At 320px (< 26rem), all 10 EQ bands render as native horizontal range inputs with zero overflow.
		const sliders = page.getByRole('slider', { name: /Hz$/ }).all();
		expect(sliders).toHaveLength(10);
		const firstSlider = page.getByRole('slider', { name: '31 Hz' });
		await expect.element(firstSlider).toBeVisible();
		expect((firstSlider.element() as HTMLInputElement).tagName).toBe('INPUT');
		expect((firstSlider.element() as HTMLInputElement).type).toBe('range');

		// Zero horizontal overflow at 320px.
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(320);

		// Applying a preset updates both the store and the visible slider values and dB readouts.
		const presetSelect = page.getByRole('combobox', { name: 'Equalizer preset' });
		await presetSelect.selectOptions('Rock');
		expect(eqStore.activePreset).toBe('Rock');
		expect([...eqStore.gains]).toEqual([...EQ_PRESETS.Rock]);
		await expect.element(firstSlider).toHaveValue('5');
		await expect.element(page.getByText('+5.0 dB').first()).toBeVisible();

		// Adjusting a band slider updates eqStore live and switches preset to Custom.
		const input = firstSlider.element() as HTMLInputElement;
		input.value = '3.5';
		input.dispatchEvent(new Event('input', { bubbles: true }));
		await expect.poll(() => eqStore.gains[0]).toBe(3.5);
		expect(eqStore.activePreset).toBeNull();
		await expect.element(page.getByText('+3.5 dB')).toBeVisible();

		// Reset to flat returns all bands to 0.0 dB.
		await page.getByRole('button', { name: 'Reset equalizer to flat' }).click();
		await expect.poll(() => eqStore.activePreset).toBe('Flat');
		await expect.element(firstSlider).toHaveValue('0');

		// Also stays on the horizontal layout with zero overflow at 390px phone viewport.
		await page.viewport(390, 844);
		await expect.element(firstSlider).toBeVisible();
		expect((firstSlider.element() as HTMLInputElement).tagName).toBe('INPUT');
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(390);
	});

	it('renders the 10-band vertical hardware console at desktop SideDrawer width (432px, >= 26rem)', async () => {
		await page.viewport(432, 844);
		await renderWithQuery(EqView, {});

		await page.getByRole('checkbox', { name: 'Enable equalizer' }).click();

		const firstSlider = page.getByRole('slider', { name: '31 Hz' });
		await expect.element(firstSlider).toBeVisible();
		await expect.element(firstSlider).toHaveAttribute('aria-orientation', 'vertical');
		expect(page.getByRole('slider', { name: /Hz$/ }).all()).toHaveLength(10);
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(432);
	});

	it('releases Hold-to-Bypass cleanly on pointerup + click and window blur, and applies standalone Auto-Headroom trim without AutoEQ', async () => {
		await page.viewport(432, 844);
		const view = await renderWithQuery(EqView, {});

		const bypassBtn = page.getByRole('button', { name: /Bypass DSP/i });
		const btnEl = bypassBtn.element() as HTMLButtonElement;

		// Pointer press-and-release followed by browser's synthetic click (detail = 1) must NOT leave DSP stuck bypassed.
		btnEl.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0 }));
		expect(gearProfilesStore.dspBypassed).toBe(true);
		btnEl.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, button: 0 }));
		expect(gearProfilesStore.dspBypassed).toBe(false);
		btnEl.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
		expect(gearProfilesStore.dspBypassed).toBe(false);

		// Holding pointerdown then losing window focus releases bypass cleanly.
		btnEl.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0 }));
		expect(gearProfilesStore.dspBypassed).toBe(true);
		window.dispatchEvent(new Event('blur'));
		expect(gearProfilesStore.dspBypassed).toBe(false);

		// Keyboard activation (detail === 0) toggles bypass cleanly.
		btnEl.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 0 }));
		expect(gearProfilesStore.dspBypassed).toBe(true);
		btnEl.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 0 }));
		expect(gearProfilesStore.dspBypassed).toBe(false);

		// With NO AutoEQ profile loaded, boosting 10-band EQ shows Trim button and applies standalone headroom trim.
		await page.getByRole('checkbox', { name: 'Enable equalizer' }).click();
		await page.getByRole('combobox', { name: 'Equalizer preset' }).selectOptions('Rock');
		const trimBtn = page.getByRole('button', { name: /Trim -\d+\.\d dB/ });
		await expect.element(trimBtn).toBeVisible();
		await trimBtn.click();
		expect(autoEqStore.headroomTrimDb).toBeLessThan(0);
		await expect.element(page.getByRole('button', { name: /Reset trim/ })).toBeVisible();

		// Unmounting while holding bypass also cleans up.
		btnEl.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0 }));
		expect(gearProfilesStore.dspBypassed).toBe(true);
		view.unmount();
		expect(gearProfilesStore.dspBypassed).toBe(false);
	});

	it('reactively handles null -> userA (with legacy migration) -> userB account transitions without state_unsafe_mutation', async () => {
		localStorage.clear();
		localStorage.setItem(
			'droppedneedle_eq_settings',
			JSON.stringify({ enabled: true, gains: [6, 0, 0, 0, 0, 0, 0, 0, 0, 0], activePreset: null })
		);

		await page.viewport(432, 844);
		await renderWithQuery(EqView, {});

		const enableSwitch = page.getByRole('checkbox', { name: 'Enable equalizer' });
		const firstSlider = page.getByRole('slider', { name: '31 Hz' });
		await expect.element(enableSwitch).not.toBeChecked();

		// Sign in as User A while EqView is mounted -> migrates legacy EQ cleanly inside Svelte 5 reactive render.
		authStore.setUser(
			toAuthUser({
				id: 'reactive-user-a',
				display_name: 'Alice',
				role: 'user',
				email: null,
				avatar_url: null,
				username: 'alice',
				username_display: 'Alice'
			})
		);
		await expect.element(enableSwitch).toBeChecked();
		await expect.element(firstSlider).toHaveAttribute('aria-valuenow', '6');
		expect(localStorage.getItem('droppedneedle_eq_settings')).toBeNull();

		// Switch to User B while mounted -> resets cleanly to User B's flat defaults with zero Svelte errors.
		authStore.setUser(
			toAuthUser({
				id: 'reactive-user-b',
				display_name: 'Bob',
				role: 'user',
				email: null,
				avatar_url: null,
				username: 'bob',
				username_display: 'Bob'
			})
		);
		await expect.element(enableSwitch).not.toBeChecked();
		await expect.element(firstSlider).toHaveAttribute('aria-valuenow', '0');
	});
});
