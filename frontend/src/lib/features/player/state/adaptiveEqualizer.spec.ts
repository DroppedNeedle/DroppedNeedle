import { expect, it } from 'vitest';
import { eqStore } from './eq.svelte';

it('restores the manual curve after using a separate adaptive curve', () => {
	const manual = Array.from({ length: 10 }, () => 2);
	const adaptive = Array.from({ length: 10 }, () => 4);
	eqStore.applyGains(manual);
	try {
		eqStore.setAdaptive(true);
		eqStore.applyAdaptive(adaptive, 'Warm');
		expect(eqStore.appliedGains).toEqual(adaptive);
		expect(eqStore.gains).toEqual(manual);
		eqStore.setAdaptive(false);
		expect(eqStore.appliedGains).toEqual(manual);
	} finally {
		eqStore.setAdaptive(false);
		eqStore.resetToFlat();
	}
});
