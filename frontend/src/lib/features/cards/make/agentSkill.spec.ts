import { describe, expect, it } from 'vitest';
import { ACTION_REGISTRY, READ_FEED_LIST } from '../runtime/manifest';
import { buildAgentBundle, buildAgentSkill } from './agentSkill';

describe('the agent skill', () => {
	it('teaches every read the bridge serves and every action, from the registry itself', () => {
		const skill = buildAgentSkill();
		for (const entry of READ_FEED_LIST) {
			expect(skill, entry.id).toContain(`- ${entry.id}: `);
		}
		for (const action of Object.keys(ACTION_REGISTRY)) {
			expect(skill, action).toContain(`- ${action}: `);
		}
		expect(skill).toContain('<script type="application/json" id="dn-card">');
		expect(skill).toContain('<script type="module">');
		for (const call of [
			'dn.read(',
			'dn.feed(',
			'dn.plugin.get(',
			'dn.player.play(',
			'dn.open(',
			'dn.favorite(',
			'dn.rate(',
			'dn.storage.get(',
			'dn.cover(',
			'dn.size',
			'dn.theme',
			'dn.spot',
			"dn.on('size' | 'theme' | 'visibility' | 'player'"
		]) {
			expect(skill, call).toContain(call);
		}
	});

	it('says no plugin route or feed is set up until the server lists some, and never invents one', () => {
		const skill = buildAgentSkill();
		expect(skill).toContain('- None set up. Do not use dn.plugin.');
		expect(skill).toContain('- None set up. Do not use dn.feed.');
	});

	it("lists the server's plugin routes and named feeds by name and note only", () => {
		const skill = buildAgentSkill({
			pluginRoutes: [
				{
					plugin: 'home-assistant',
					method: 'POST',
					path: 'amp/power',
					description: 'Turns the amp on.'
				}
			],
			namedFeeds: [{ slug: 'living-room-amp', format: 'json', description: 'Amp state.' }]
		});
		expect(skill).toContain('- home-assistant  POST amp/power  Turns the amp on.');
		expect(skill).toContain('- living-room-amp  JSON  Amp state.');
	});

	it('holds no personal data: the same text whoever copies it, with no ids, hosts or names', () => {
		const skill = buildAgentSkill();
		expect(buildAgentSkill()).toBe(skill);
		expect(skill).not.toMatch(/https?:\/\//);
		expect(skill).not.toMatch(/\b(?:cc|usr|user)_[0-9a-f]{6,}/i);
		expect(skill).not.toMatch(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}/i);
		expect(skill).not.toMatch(/@[a-z0-9-]+\.[a-z]{2,}/i);
		expect(skill).not.toMatch(/\u2014/);
	});

	it('bundles the skill with the card, its last 20 errors and its size for Copy for agent', () => {
		const errors = Array.from({ length: 25 }, (_, index) => `Error ${index + 1}`);
		const bundle = buildAgentBundle({
			skill: 'SKILL',
			code: '<div>card</div>',
			errors,
			size: '1/2 · 2 rows',
			receipt: ['READS: Now playing']
		});
		expect(bundle.startsWith('SKILL')).toBe(true);
		expect(bundle).toContain('Shown at 1/2 · 2 rows.');
		expect(bundle).toContain('- READS: Now playing');
		expect(bundle).toContain('Its last 20 errors:');
		expect(bundle).not.toContain('- Error 5\n');
		expect(bundle).toContain('- Error 25');
		expect(bundle).toContain('```html\n<div>card</div>\n```');
	});
});
