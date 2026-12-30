import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';

import type {
	LibraryManagementProfile,
	NamingRulesPreviewRequest,
	PathRule
} from '$lib/features/library-management/queries/types';
import { apiError, fakeApi, type FakeRequest, type RouteData } from '$lib/test/api';
import { baseSettings } from '$lib/test/libraryManagementTestFixtures';
import { renderWithQuery } from '$lib/test/render';
import RulesCustomizeSheet from './RulesCustomizeSheet.svelte';

type Answer = RouteData<'POST /api/v3/settings/library/naming-rules-preview'>;

const PREVIEW = 'POST /api/v3/settings/library/naming-rules-preview';
const EXAMPLES = [
	'one_disc',
	'two_discs',
	'single',
	'ep',
	'live',
	'demo',
	'soundtrack',
	'compilation'
] as const;
const MULTI_DISC = ['two_discs', 'live'];
// What each word in a condition takes, standing in for the server's script.
const TAKES: [string, string[]][] = [
	['is_multi_disc', MULTI_DISC],
	['"single"', ['single']],
	['"ep"', ['ep']],
	['live', ['live']],
	['demo', ['demo']]
];

// A stand-in for the server: the first rule whose condition takes an example
// places it, and `{albm}` in a template is a misspelt value.
function answer(request: FakeRequest): Answer {
	const body = request.body as NamingRulesPreviewRequest;
	const rules = body.path_rules ?? [];
	const typo = (template: string) => {
		const at = template.indexOf('{albm}');
		return at < 0
			? null
			: {
					line: 1,
					column: at + 2,
					message: 'Unknown value "albm".',
					suggestion: { found: 'albm', name: 'album' }
				};
	};
	return {
		naming_fault: null,
		multi_disc_fault: null,
		rule_faults: rules.map((rule) => ({
			id: rule.id,
			condition_fault: null,
			template_fault: typo(rule.template),
			multi_disc_fault: null
		})),
		samples: EXAMPLES.map((sample) => {
			const index = rules.findIndex((rule) =>
				TAKES.some(
					([word, examples]) =>
						rule.condition.toLowerCase().includes(word) && examples.includes(sample)
				)
			);
			const rule: PathRule | undefined = rules[index];
			const fault = rule ? typo(rule.template) : null;
			const multiDisc = MULTI_DISC.includes(sample);
			return {
				sample,
				matched_rule_index: rule ? index : null,
				matched_rule_id: rule?.id ?? null,
				matched_rule_label: rule?.label ?? null,
				used_multi_disc: multiDisc && Boolean(rule ? rule.multi_disc_template : true),
				path: fault ? null : `${rule?.label ?? 'Default'}/${sample}.flac`,
				empty_name_parts: null,
				fault
			};
		})
	};
}

function profileWith(rules: PathRule[]): LibraryManagementProfile {
	const profile = structuredClone(baseSettings().profiles[0]);
	profile.organization.path_rules = rules;
	return profile;
}

async function renderSheet(rules: PathRule[]) {
	const settings = baseSettings();
	const onapply = vi.fn();
	await renderWithQuery(RulesCustomizeSheet, {
		open: true,
		initialTab: 'naming',
		profile: profileWith(rules),
		namingScripts: settings.naming_scripts,
		taggingScripts: [],
		managedFields: settings.managed_fields,
		onapply
	});
	return onapply;
}

const preview = () => page.getByRole('complementary', { name: /Where each type lands/ });

describe('path rules in the customize sheet', () => {
	it('adds release-type rules without an expression and keeps typed drafts for the whole edit', async () => {
		const api = fakeApi({
			[PREVIEW]: answer,
			'POST /api/v3/settings/library/script-preview': { fault: null, samples: [] }
		});
		const onapply = await renderSheet([]);

		await page.getByRole('button', { name: 'Single or EP' }).click();
		await expect
			.element(page.getByRole('combobox', { name: 'Match', exact: true }))
			.toHaveValue('single_or_ep');
		await expect
			.element(page.getByRole('textbox', { name: 'Name', exact: true }))
			.toHaveValue('Singles and EPs');
		await expect
			.element(preview().getByRole('button', { name: 'Rule 1, Singles and EPs' }).first())
			.toBeVisible();

		// The multi-disc layout starts from the template, and survives off and on.
		const multiDisc = page.getByRole('checkbox', {
			name: 'Different layout for multi-disc releases'
		});
		await multiDisc.click();
		const layout = page.getByRole('textbox', { name: 'Multi-disc template', exact: true });
		await expect
			.element(layout)
			.toHaveValue(
				'{albumartist}/{display_release_type}s/{album}{conditional(is_empty(year), "", concat(" (", year, ")"))}/{default(medium_format, "Disc")} - {disc:02d}/{track:02d} - {title}.{ext}'
			);
		await layout.fill('{albumartist}/Disc {disc}/{title}.{ext}');
		await multiDisc.click();
		await expect.element(layout).not.toBeInTheDocument();
		await multiDisc.click();
		await expect.element(layout).toHaveValue('{albumartist}/Disc {disc}/{title}.{ext}');

		// Custom starts from the preset's expression; typed text survives a
		// trip to another Match, and the name follows while it is a default.
		const match = page.getByRole('combobox', { name: 'Match', exact: true });
		await match.selectOptions('custom');
		const condition = page.getByRole('textbox', { name: 'Condition expression', exact: true });
		await expect
			.element(condition)
			.toHaveValue(
				'or(equals(primary_release_type, "Single"), equals(primary_release_type, "EP"))'
			);
		await condition.fill('equals(primary_release_type, "EP")');
		await match.selectOptions('live');
		await expect.element(condition).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('textbox', { name: 'Name', exact: true }))
			.toHaveValue('Live albums');
		await match.selectOptions('custom');
		await expect.element(condition).toHaveValue('equals(primary_release_type, "EP")');

		await expect
			.poll(() => (api.calls(PREVIEW).at(-1)?.body as NamingRulesPreviewRequest).path_rules?.[0])
			.toMatchObject({ multi_disc_template: '{albumartist}/Disc {disc}/{title}.{ext}' });

		// Off means the layout is left out of what is saved, never sent blank.
		await multiDisc.click();
		await page.getByRole('button', { name: 'Done' }).click();
		const applied = onapply.mock.calls[0][0] as { profile: LibraryManagementProfile };
		const [rule] = applied.profile.organization.path_rules ?? [];
		expect(rule).toMatchObject({
			label: 'Custom rule',
			condition: 'equals(primary_release_type, "EP")'
		});
		expect(rule).not.toHaveProperty('multi_disc_template');
	});

	it('flags a preset rule an earlier rule always beats and moves it above', async () => {
		fakeApi({
			[PREVIEW]: answer,
			'POST /api/v3/settings/library/script-preview': { fault: null, samples: [] }
		});
		await renderSheet([
			{
				id: 'r-multi',
				label: 'Box sets',
				condition: 'is_multi_disc',
				template: 'Box sets/{album}/{title}.{ext}'
			},
			{
				id: 'r-live',
				label: 'Live albums',
				condition: 'contains(release_type, "live")',
				template: 'Live/{album}/{title}.{ext}'
			}
		]);

		const liveRow = page.getByRole('button', { name: /^Rule 2: Live albums/ });
		await expect.element(liveRow).toHaveTextContent(/Live album.*Never reached/);
		await liveRow.click();
		await expect
			.element(page.getByText('The Live example never reaches this rule. Rule 1 catches it first.'))
			.toBeVisible();
		await page.getByRole('button', { name: 'Move above rule 1' }).click();

		await expect.element(page.getByRole('button', { name: /^Rule 1: Live albums/ })).toBeVisible();
		await expect.element(page.getByText('Never reached')).not.toBeInTheDocument();
		await expect
			.element(preview().getByRole('button', { name: 'Rule 1, Live albums' }))
			.toBeVisible();
	});

	it('shows a server fault on its rule with a fix, and blocks Done only on reported faults', async () => {
		let server: 'answers' | 'holds' | 'fails' = 'answers';
		fakeApi({
			[PREVIEW]: (request) =>
				server === 'fails'
					? apiError(500, 'INTERNAL')
					: server === 'holds'
						? new Promise<Answer>(() => {})
						: answer(request),
			'POST /api/v3/settings/library/script-preview': { fault: null, samples: [] }
		});
		await renderSheet([
			{
				id: 'r-demo',
				label: 'Demos',
				condition: 'contains(secondary_release_types, "Demo")',
				template: 'Demos/{albm}/{title}.{ext}'
			}
		]);

		const row = page.getByRole('button', { name: /^Rule 1: Demos/ });
		await expect.element(row).toHaveTextContent(/Error/);
		await expect.element(row).toHaveAttribute('aria-expanded', 'true');
		await expect.element(page.getByText('Rule 1 has an error in its path template.')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Done' })).toBeDisabled();
		await expect.element(page.getByText(/"albm" isn't a value/).first()).toBeVisible();

		// The fault was on the old text: Done is free before the next answer.
		server = 'holds';
		await page.getByRole('button', { name: 'Use "album"' }).click();
		await expect
			.element(page.getByRole('textbox', { name: 'Path template', exact: true }))
			.toHaveValue('Demos/{album}/{title}.{ext}');
		await expect.element(page.getByRole('button', { name: 'Done' })).toBeEnabled();
		server = 'answers';

		// The preview's rule badge opens its rule.
		await row.click();
		await expect.element(row).toHaveAttribute('aria-expanded', 'false');
		await preview().getByRole('button', { name: 'Rule 1, Demos' }).click();
		await expect.element(row).toHaveAttribute('aria-expanded', 'true');

		// A failed check offers a retry and never blocks Done.
		server = 'fails';
		await page
			.getByRole('textbox', { name: 'Path template', exact: true })
			.fill('Demos/{album} ({year})/{title}.{ext}');
		await expect.element(page.getByText("Couldn't check the paths.")).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Done' })).toBeEnabled();
		server = 'answers';
		await page.getByRole('button', { name: 'Retry' }).click();
		await expect.element(page.getByText("Couldn't check the paths.")).not.toBeInTheDocument();
	});
});
