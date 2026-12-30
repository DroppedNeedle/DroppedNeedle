import { page } from 'vitest/browser';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';

import type { AudioEngine } from '../playback/audioEngine';
import type { NowPlaying } from '../playback/types';
import { crossfeedStore } from '../state/crossfeed.svelte';
import { playerStore } from '../state/player.svelte';
import { playbackTelemetry } from '../state/playbackTelemetry.svelte';
import SignalPathBadge from './SignalPathBadge.svelte';
import SignalPathReceipt from './SignalPathReceipt.svelte';

function mockEngine(state: AudioContextState, sampleRate: number): AudioEngine {
	return {
		state,
		sampleRate,
		onStateChange: () => () => {}
	} as unknown as AudioEngine;
}

describe('SignalPathReceipt', () => {
	afterEach(() => {
		playbackTelemetry.attachEngine(null);
		playbackTelemetry.reset();
		vi.restoreAllMocks();
	});

	it('traces direct lossless FLAC, server Opus transcode bitrate, remote Jellyfin, YouTube bypass, and suspended AudioContext', async () => {
		const baseTrack: NowPlaying = {
			albumId: 'alb-1',
			albumName: 'In Rainbows',
			artistName: 'Radiohead',
			coverUrl: null,
			sourceType: 'local',
			trackSourceId: 'trk-1',
			trackName: 'Weird Fishes',
			format: 'flac',
			bitDepth: 24,
			sampleRate: 96000,
			audioChannels: 2
		};

		// 1. Direct lossless FLAC with v3 forensics + browser resample note
		const npSpy = vi.spyOn(playerStore, 'nowPlaying', 'get').mockReturnValue(baseTrack);
		const convSpy = vi.spyOn(playerStore, 'converting', 'get').mockReturnValue(false);
		playbackTelemetry.attachEngine(mockEngine('running', 48000));
		playbackTelemetry.setLoudness(
			{
				dr_score: 11.4,
				lra_lu: 7.4,
				true_peak_dbtp: -0.4,
				flac_md5_status: 'pass',
				bit_depth_padded: false,
				effective_bit_depth: 24,
				track_gain_db: -7.2
			},
			null
		);

		const first = await render(SignalPathReceipt, {
			open: true,
			placement: 'sheet',
			onclose: () => {}
		});
		const receipt = page.getByTestId('signal-path-receipt');
		await expect.element(receipt).toHaveTextContent('FLAC 24-bit / 96 kHz / Stereo');
		await expect.element(receipt).toHaveTextContent('Effective 24-bit');
		await expect.element(receipt).toHaveTextContent('MD5 Verified');
		await expect.element(receipt).toHaveTextContent('DR11');
		await expect.element(receipt).toHaveTextContent('Direct lossless stream');
		await expect.element(receipt).toHaveTextContent('AudioContext @ 48.0 kHz');
		await expect.element(receipt).toHaveTextContent('Browser resamples 96.0 kHz -> 48.0 kHz');
		// Honest purity badge: resampling 96 kHz -> 48 kHz must show Resampled, never Bit-transparent.
		await expect.element(receipt).toHaveTextContent('Resampled');
		await expect.element(receipt).not.toHaveTextContent('Bit-transparent');
		// Sheet modal renders the heading once via Modal, never duplicated inside the receipt body.
		expect(document.querySelectorAll('.dn-sig__title').length).toBe(0);
		first.unmount();

		// 1a. Lossless-to-lossless transcode (ALAC -> FLAC) + digital volume attenuation + upsampled hi-res note
		convSpy.mockReturnValue(true);
		playbackTelemetry.setTranscodeFormat('flac');
		vi.spyOn(playerStore, 'volume', 'get').mockReturnValue(50);
		npSpy.mockReturnValue({
			...baseTrack,
			format: 'alac',
			sampleRate: 48000
		});
		playbackTelemetry.setLoudness({}, null);
		const losslessTranscodeView = await render(SignalPathReceipt, {
			open: true,
			placement: 'sheet',
			onclose: () => {}
		});
		const ltReceipt = page.getByTestId('signal-path-receipt');
		await expect.element(ltReceipt).toHaveTextContent('Lossless transcode');
		await expect.element(ltReceipt).toHaveTextContent('Digital volume attenuation (50%)');
		await expect.element(page.getByRole('button', { name: /Open Sound DSP/ })).toBeVisible();
		playbackTelemetry.setLoudness({ transcode_verdict: 'upsampled_hires' }, null);
		await expect.element(ltReceipt).toHaveTextContent('Upsampled hi-res (band-limited)');
		losslessTranscodeView.unmount();
		convSpy.mockReturnValue(false);
		playbackTelemetry.setTranscodeFormat(null);
		vi.spyOn(playerStore, 'volume', 'get').mockReturnValue(100);
		npSpy.mockReturnValue(baseTrack);

		// 1b. Suspect transcode purity badge + unavailable BS2B crossfeed notice
		vi.spyOn(crossfeedStore, 'preset', 'get').mockReturnValue('default');
		vi.spyOn(crossfeedStore, 'supported', 'get').mockReturnValue(false);
		playbackTelemetry.setLoudness(
			{
				transcode_verdict: 'suspect',
				spectral_cutoff_hz: 16100
			},
			null
		);
		const suspectView = await render(SignalPathReceipt, {
			open: true,
			placement: 'sheet',
			onclose: () => {}
		});
		await expect.element(page.getByTestId('signal-path-receipt')).toHaveTextContent('Suspect');
		await expect
			.element(page.getByTestId('signal-path-receipt'))
			.toHaveTextContent('BS2B Crossfeed: Unavailable in this browser');
		suspectView.unmount();
		vi.spyOn(crossfeedStore, 'preset', 'get').mockReturnValue('off');
		vi.spyOn(crossfeedStore, 'supported', 'get').mockReturnValue(true);

		// 2. Server transcode -> Opus 128 kbps + iOS suspended AudioContext warning
		convSpy.mockReturnValue(true);
		playbackTelemetry.setTranscodeFormat('opus');
		playbackTelemetry.setTranscodeBitrates({
			opus_kbps: 128,
			mp3_kbps: 192,
			max_bitrate_kbps: 320
		});
		playbackTelemetry.attachEngine(mockEngine('suspended', 48000));

		const second = await render(SignalPathReceipt, {
			open: true,
			placement: 'sheet',
			onclose: () => {}
		});
		await expect
			.element(page.getByTestId('signal-path-receipt'))
			.toHaveTextContent('Server transcode -> Opus 128 kbps');
		await expect
			.element(page.getByTestId('signal-path-receipt'))
			.toHaveTextContent('AudioContext suspended - tap Play to resume Web Audio DSP');
		second.unmount();

		// 3. Remote Jellyfin relay
		convSpy.mockReturnValue(false);
		playbackTelemetry.setTranscodeFormat(null);
		playbackTelemetry.attachEngine(mockEngine('running', 48000));
		npSpy.mockReturnValue({
			...baseTrack,
			sourceType: 'jellyfin',
			format: 'flac',
			bitDepth: 16,
			sampleRate: 44100
		});

		const third = await render(SignalPathReceipt, {
			open: true,
			placement: 'sheet',
			onclose: () => {}
		});
		await expect
			.element(page.getByTestId('signal-path-receipt'))
			.toHaveTextContent('Remote Jellyfin relay');
		await expect
			.element(page.getByTestId('signal-path-receipt'))
			.toHaveTextContent('Remote media server (local forensics unavailable)');
		third.unmount();

		// 4. YouTube embed -> Browser DSP bypassed
		npSpy.mockReturnValue({
			...baseTrack,
			sourceType: 'youtube',
			format: undefined,
			bitDepth: null,
			sampleRate: null
		});

		const fourth = await render(SignalPathReceipt, {
			open: true,
			placement: 'sheet',
			onclose: () => {}
		});
		await expect
			.element(page.getByTestId('signal-path-receipt'))
			.toHaveTextContent('Browser DSP bypassed');
		fourth.unmount();
	});

	it('renders honest Sonos LAN direct and FLAC conversion stages without Jam prefix or Sound DSP button', async () => {
		const localTrack: NowPlaying = {
			albumId: 'alb-sonos',
			albumName: 'Geogaddi',
			artistName: 'Boards of Canada',
			coverUrl: null,
			sourceType: 'local',
			trackSourceId: 'trk-sonos',
			trackName: 'Music Is Math',
			format: 'flac',
			bitDepth: 16,
			sampleRate: 44100,
			audioChannels: 2
		};
		vi.spyOn(playerStore, 'nowPlaying', 'get').mockReturnValue(localTrack);
		vi.spyOn(playerStore, 'converting', 'get').mockReturnValue(false);

		// 1. Sonos Direct
		const sharedSpy = vi.spyOn(playerStore, 'shared', 'get').mockReturnValue({
			name: 'Sonos · Living Room',
			Panel: SignalPathReceipt as never,
			line: 'Sonos · Living Room',
			count: 2,
			upcoming: 2,
			locked: null,
			playLocked: null,
			takesNext: true,
			passes: () => 0,
			elsewhere: true,
			remoteOutput: {
				transport: 'sonos_lan',
				roomName: 'Living Room',
				playing: true,
				maxBitDepth: 24,
				volume: 55,
				muted: false,
				converted: false,
				targetRate: 44100,
				targetBits: 16
			},
			play: () => true,
			add: () => {},
			resume: () => true,
			close: () => true
		});

		const directView = await render(SignalPathReceipt, {
			open: true,
			placement: 'sheet',
			onclose: () => {}
		});
		const directReceipt = page.getByTestId('signal-path-receipt');
		await expect.element(directReceipt).toHaveTextContent('Sonos Direct');
		await expect.element(directReceipt).toHaveTextContent('Direct lossless stream to Sonos (LAN)');
		await expect.element(directReceipt).toHaveTextContent('Bypassed (remote speaker)');
		await expect.element(directReceipt).toHaveTextContent('Sonos · Living Room');
		await expect.element(directReceipt).toHaveTextContent('Local network (UPnP) · Volume 55%');
		await expect.element(directReceipt).not.toHaveTextContent('Jam:');
		await expect
			.element(page.getByRole('button', { name: /Open Sound DSP/ }))
			.not.toBeInTheDocument();
		directView.unmount();

		// 2. Sonos FLAC conversion (e.g. hi-res 96 kHz / 24-bit on S1 16-bit / 48 kHz)
		sharedSpy.mockReturnValue({
			name: 'Sonos · Kitchen',
			Panel: SignalPathReceipt as never,
			line: 'Sonos · Kitchen',
			count: 0,
			upcoming: 0,
			locked: null,
			playLocked: null,
			takesNext: true,
			passes: () => 0,
			elsewhere: true,
			remoteOutput: {
				transport: 'sonos_lan',
				roomName: 'Kitchen',
				playing: true,
				maxBitDepth: 16,
				volume: 30,
				muted: false,
				converted: true,
				targetRate: 48000,
				targetBits: 16
			},
			play: () => true,
			add: () => {},
			resume: () => true,
			close: () => true
		});

		const flacView = await render(SignalPathReceipt, {
			open: true,
			placement: 'sheet',
			onclose: () => {}
		});
		const flacReceipt = page.getByTestId('signal-path-receipt');
		await expect.element(flacReceipt).toHaveTextContent('Sonos FLAC');
		await expect.element(flacReceipt).toHaveTextContent('Server transcode -> FLAC 48 kHz / 16-bit');
		await expect.element(flacReceipt).toHaveTextContent('Sonos · Kitchen');
		await expect.element(flacReceipt).not.toHaveTextContent('Jam:');
		flacView.unmount();

		// 3. ALAC-in-M4A direct lossless on Sonos S2 -> teal ok tone + Direct lossless stream
		const npSpy = vi.spyOn(playerStore, 'nowPlaying', 'get').mockReturnValue({
			...localTrack,
			format: 'alac',
			bitDepth: 24,
			sampleRate: 48000
		});
		sharedSpy.mockReturnValue({
			name: 'Sonos · Living Room',
			Panel: SignalPathReceipt as never,
			line: 'Sonos · Living Room',
			count: 0,
			upcoming: 0,
			locked: null,
			playLocked: null,
			takesNext: true,
			passes: () => 0,
			elsewhere: true,
			remoteOutput: {
				transport: 'sonos_lan',
				roomName: 'Living Room',
				playing: true,
				maxBitDepth: 24,
				volume: 50,
				muted: false,
				converted: false,
				targetRate: 48000,
				targetBits: 24
			},
			play: () => true,
			add: () => {},
			resume: () => true,
			close: () => true
		});
		const alacView = await render(SignalPathReceipt, {
			open: true,
			placement: 'sheet',
			onclose: () => {}
		});
		await expect
			.element(page.getByTestId('signal-path-receipt'))
			.toHaveTextContent('Direct lossless stream to Sonos (LAN)');
		expect(
			page.getByTestId('signal-path-purity').element().classList.contains('dn-sig__badge--ok')
		).toBe(true);
		alacView.unmount();

		// 4. Lossy MP3 direct on Sonos -> neutral tone (never teal ok!) + Direct stream
		npSpy.mockReturnValue({
			...localTrack,
			format: 'mp3',
			bitDepth: null,
			bitRate: 320,
			sampleRate: 44100
		});
		const mp3View = await render(SignalPathReceipt, {
			open: true,
			placement: 'sheet',
			onclose: () => {}
		});
		await expect
			.element(page.getByTestId('signal-path-receipt'))
			.toHaveTextContent('Direct stream to Sonos (LAN)');
		expect(
			page.getByTestId('signal-path-purity').element().classList.contains('dn-sig__badge--ok')
		).toBe(false);
		mp3View.unmount();
	});
	it('reports Sonos Cloud transport honestly as Direct lossless stream to Sonos (Cloud)', async () => {
		const localTrack: NowPlaying = {
			albumId: 'alb-sonos',
			albumName: 'Geogaddi',
			artistName: 'Boards of Canada',
			coverUrl: null,
			sourceType: 'local',
			trackSourceId: 'trk-sonos',
			trackName: 'Music Is Math',
			format: 'flac',
			bitDepth: 16,
			sampleRate: 44100,
			audioChannels: 2
		};
		vi.spyOn(playerStore, 'nowPlaying', 'get').mockReturnValue(localTrack);
		vi.spyOn(playerStore, 'converting', 'get').mockReturnValue(false);
		vi.spyOn(playerStore, 'shared', 'get').mockReturnValue({
			name: 'Sonos · TV',
			Panel: SignalPathReceipt as never,
			line: 'Sonos · TV',
			count: 0,
			upcoming: 0,
			locked: null,
			playLocked: null,
			takesNext: true,
			passes: () => 0,
			elsewhere: true,
			remoteOutput: {
				transport: 'sonos_cloud',
				roomName: 'TV',
				playing: true,
				maxBitDepth: 24,
				volume: 55,
				muted: false,
				converted: false,
				targetRate: 44100,
				targetBits: 16
			},
			play: () => true,
			add: () => {},
			resume: () => true,
			close: () => true
		});
		const view = await render(SignalPathReceipt, {
			open: true,
			placement: 'sheet',
			onclose: () => {}
		});
		const receipt = page.getByTestId('signal-path-receipt');
		await expect.element(receipt).toHaveTextContent('Direct lossless stream to Sonos (Cloud)');
		await expect
			.element(receipt)
			.toHaveTextContent('Bit-exact HTTP range stream fetched by Sonos Cloud');
		await expect.element(receipt).toHaveTextContent('Sonos Cloud · Volume 55%');
		await expect.element(receipt).toHaveTextContent('Bypassed (remote speaker)');
		await expect.element(receipt).not.toHaveTextContent('Jam:');
		view.unmount();
	});

	it('renders remote Sonos chip labels and tones for direct lossless vs lossy and FLAC conversion', async () => {
		const localTrack: NowPlaying = {
			albumId: 'alb-sonos',
			albumName: 'Geogaddi',
			artistName: 'Boards of Canada',
			coverUrl: null,
			sourceType: 'local',
			trackSourceId: 'trk-sonos',
			trackName: 'Music Is Math',
			format: 'flac',
			bitDepth: 16,
			sampleRate: 44100,
			audioChannels: 2
		};
		vi.spyOn(playerStore, 'nowPlaying', 'get').mockReturnValue(localTrack);
		vi.spyOn(playerStore, 'converting', 'get').mockReturnValue(false);
		const sharedSpy = vi.spyOn(playerStore, 'shared', 'get');
		const makeShared = (converted: boolean) => ({
			name: 'Sonos · Living Room',
			Panel: SignalPathReceipt as never,
			line: 'Sonos · Living Room',
			count: 0,
			upcoming: 0,
			locked: null,
			playLocked: null,
			takesNext: true,
			passes: () => 0,
			elsewhere: true,
			remoteOutput: {
				transport: 'sonos_lan' as const,
				roomName: 'Living Room',
				playing: true,
				maxBitDepth: 24,
				volume: 50,
				muted: false,
				converted,
				targetRate: 48000,
				targetBits: converted ? 16 : 24
			},
			play: () => true,
			add: () => {},
			resume: () => true,
			close: () => true
		});

		sharedSpy.mockReturnValue(makeShared(false));
		const direct = await render(SignalPathBadge, {
			codec: 'flac',
			bitDepth: 24,
			sampleRate: 48000
		});
		const directChip = page.getByText('Sonos Direct');
		await expect.element(directChip).toBeInTheDocument();
		expect(directChip.element().className).toContain('text-success');
		direct.unmount();

		sharedSpy.mockReturnValue(makeShared(false));
		const lossy = await render(SignalPathBadge, {
			codec: 'mp3',
			bitDepth: null,
			bitrate: 320,
			sampleRate: 44100
		});
		const lossyChip = page.getByText('Sonos Direct');
		await expect.element(lossyChip).toBeInTheDocument();
		expect(lossyChip.element().className).not.toContain('text-success');
		expect(lossyChip.element().className).toContain('text-base-content');
		lossy.unmount();

		sharedSpy.mockReturnValue(makeShared(true));
		const converted = await render(SignalPathBadge, {
			codec: 'flac',
			bitDepth: 24,
			sampleRate: 96000
		});
		const flacChip = page.getByText('Sonos FLAC');
		await expect.element(flacChip).toBeInTheDocument();
		expect(flacChip.element().className).toContain('text-success');
		converted.unmount();
	});
});
