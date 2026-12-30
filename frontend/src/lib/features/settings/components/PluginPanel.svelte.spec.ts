import { page } from 'vitest/browser';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { fakeApi, textReply, type RouteData } from '$lib/test/api';

const h = vi.hoisted(() => ({ address: '', probed: false }));
vi.mock('$lib/api/api-utils', () => ({
	getApiUrl: (path: string) => (h.probed && path.endsWith('/ui/panel') ? h.address : path)
}));

import PluginPanel from './PluginPanel.svelte';

type Heard = { from: string; asked?: boolean; reply?: unknown };

/**
 * A page for a sandboxed frame: it asks the parent for `health.get`, says it
 * has asked, and passes on whatever the parent answers.
 */
function framePage(from: string): string {
	const script =
		`addEventListener('message',(e)=>parent.postMessage({from:'${from}',reply:e.data},'*'));` +
		`parent.postMessage({id:1,method:'health.get'},'*');` +
		`parent.postMessage({from:'${from}',asked:true},'*');`;
	return 'data:text/html,' + encodeURIComponent(`<!doctype html><script>${script}</` + `script>`);
}

describe('PluginPanel', () => {
	const heard: Heard[] = [];
	const listen = (event: MessageEvent): void => {
		const data = event.data as Heard | null;
		if (data && typeof data.from === 'string') heard.push(data);
	};
	let stranger: HTMLIFrameElement | null = null;

	afterEach(() => {
		window.removeEventListener('message', listen);
		stranger?.remove();
		stranger = null;
		heard.length = 0;
		h.probed = false;
	});

	it('frames the served page sandboxed and answers only that frame', async () => {
		const api = fakeApi({
			'GET /api/v3/plugins/{name}/ui/panel': () => {
				h.probed = true;
				return textReply(200, '');
			},
			'GET /api/v3/plugins': {
				plugins: [
					{
						name: 'toy',
						enabled: true,
						error: null,
						active_capabilities: ['indexer'],
						settings_values: {}
					}
				]
			} as unknown as RouteData<'GET /api/v3/plugins'>
		});
		h.address = framePage('panel');
		window.addEventListener('message', listen);

		await render(PluginPanel, { pluginName: 'toy', displayName: 'Toy' });

		const frame = page.getByTitle('Toy panel');
		await expect.element(frame).toHaveAttribute('sandbox', 'allow-scripts');
		await expect.element(frame).toHaveAttribute('src', h.address);
		await expect.element(frame).not.toHaveAttribute('srcdoc');
		await expect
			.poll(() => heard.find((message) => message.from === 'panel' && message.reply))
			.toEqual({
				from: 'panel',
				reply: {
					id: 1,
					result: { enabled: true, error: null, active_capabilities: ['indexer'] }
				}
			});

		// Another sandboxed frame has the same opaque origin, so only the source
		// check tells it from the panel.
		stranger = document.createElement('iframe');
		stranger.setAttribute('sandbox', 'allow-scripts');
		stranger.src = framePage('stranger');
		document.body.append(stranger);
		await expect
			.poll(() => heard.some((message) => message.from === 'stranger' && message.asked))
			.toBe(true);

		expect(api.calls('GET /api/v3/plugins')).toHaveLength(1);
		expect(heard.some((message) => message.from === 'stranger' && message.reply)).toBe(false);
	});
});
