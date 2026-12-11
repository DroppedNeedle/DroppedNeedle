import { expect, it } from 'vitest';
import { eqStore } from './eq.svelte';

it('restores the manual curve after using a separate adaptive curve', () => {
	const manual = Array.from({ length: 10 }, () => 2);
	const adaptive = Array.from({ length: 10 }, () => 4);
	eqStore.applyGains(manual);
	try {
		eqStore.setMode('adaptive');
		eqStore.setMusicEnabled(true);
		eqStore.applyAdaptive(adaptive, 'Warm');
		expect(eqStore.appliedGains).toEqual(adaptive);
		expect(eqStore.gains).toEqual(manual);
		eqStore.setMode('manual');
		expect(eqStore.appliedGains).toEqual(manual);
	} finally {
		eqStore.setMusicEnabled(false);
		eqStore.setMode('manual');
		eqStore.resetToFlat();
	}
});

it('restores separate output corrections and layers them with the music curve', () => {
	const manual = Array.from({ length: 10 }, () => 2);
	eqStore.applyGains(manual);
	try {
		eqStore.setMode('adaptive');
		eqStore.setOutputEnabled(true);
		expect(eqStore.addOutput('Headphones')).toBe(true);
		expect(eqStore.appliedGains[0]).toBe(0);
		eqStore.setOutputBandGain(0, 3);
		expect(eqStore.appliedGains[0]).toBe(3);
		expect(eqStore.addOutput('Speakers')).toBe(true);
		expect(eqStore.appliedGains[0]).toBe(0);
		eqStore.selectOutput('Headphones');
		expect(eqStore.appliedGains[0]).toBe(3);
		eqStore.setMusicEnabled(true);
		eqStore.applyAdaptive(
			Array.from({ length: 10 }, () => 4),
			'Warm'
		);
		expect(eqStore.appliedGains[0]).toBe(7);
		eqStore.setMode('manual');
		expect(eqStore.appliedGains).toEqual(manual);
		eqStore.setMode('adaptive');
		expect(eqStore.appliedGains[0]).toBe(7);
		eqStore.setOutputBandGain(0, 12);
		expect(eqStore.appliedGains[0]).toBe(12);
		eqStore.setOutputEnabled(false);
		expect(eqStore.appliedGains[0]).toBe(4);
		eqStore.setMusicEnabled(false);
		expect(eqStore.appliedGains[0]).toBe(0);
		eqStore.setMode('manual');
		expect(eqStore.appliedGains).toEqual(manual);
	} finally {
		eqStore.setMusicEnabled(false);
		eqStore.selectOutput('Headphones');
		eqStore.removeOutput();
		eqStore.selectOutput('Speakers');
		eqStore.removeOutput();
		eqStore.setOutputEnabled(false);
		eqStore.setMode('manual');
		eqStore.resetToFlat();
	}
});
