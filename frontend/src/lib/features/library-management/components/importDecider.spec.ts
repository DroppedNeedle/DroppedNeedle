import { describe, expect, it } from 'vitest';

import type { LibraryManagementSettings } from '../queries/types';
import { decideImport, importSwitchesLine } from './importDecider';

type Assignment = LibraryManagementSettings['root_assignments'][number];

function rules(
	assignment: Partial<Assignment> | null,
	organization = { rename_enabled: true, move_enabled: true }
): Pick<LibraryManagementSettings, 'root_assignments' | 'profiles' | 'default_profile_id'> {
	return {
		default_profile_id: 'tidy',
		profiles: [{ id: 'tidy', organization } as LibraryManagementSettings['profiles'][number]],
		root_assignments: assignment
			? [
					{
						root_id: 'main',
						enabled: true,
						automatic_acquisitions: true,
						automatic_drop_imports: true,
						automatic_scan_discovered: false,
						profile_id: null,
						overrides: null,
						...assignment
					} as Assignment
				]
			: []
	};
}

const automatic = { id: 'main', label: 'Main', policy: 'automatic' as const };

// Mirrors `try_plan_single_pass` in server/library/src/import/mod.rs.
describe('who decides how an album lands in a folder', () => {
	it.each([
		{
			when: 'the folder is not identified automatically',
			folder: { ...automatic, policy: 'local_metadata' as const },
			given: rules({}),
			line: "Main uses these switches. It isn't identified automatically, so its Rules don't apply."
		},
		{
			when: 'DroppedNeedle does not organize the folder',
			given: rules({ enabled: false }),
			line: "Main uses these switches. DroppedNeedle doesn't organize it. Turn that on in Rules and its Rules decide instead."
		},
		{
			when: 'the folder has no stored assignment, so it is organized with every trigger off',
			given: rules(null),
			line: 'Main uses these switches. Automatic organizing is off for it. Turn that on and its Rules decide instead.'
		},
		{
			when: 'automatic organizing is off for both arrivals',
			given: rules({ automatic_acquisitions: false, automatic_drop_imports: false }),
			line: 'Main uses these switches. Automatic organizing is off for it. Turn that on and its Rules decide instead.'
		},
		{
			when: 'its Rules wait for a review',
			given: rules({}),
			stale: ['main'],
			line: 'Main uses these switches until its Rules are reviewed and turned on.'
		},
		{
			when: 'Rules decide for both and rename',
			given: rules({}),
			line: 'Main follows its Rules for new downloads and uploads, not these switches.'
		},
		{
			when: 'Rules decide but neither rename nor move',
			given: rules({}, { rename_enabled: false, move_enabled: false }),
			line: "Main follows its Rules for new downloads and uploads, not these switches. Its Rules don't rename or move, so File naming still places the files."
		},
		{
			when: "a folder's own override turns renaming back on",
			given: rules(
				{
					overrides: { rename_enabled: true } as Assignment['overrides']
				},
				{ rename_enabled: false, move_enabled: false }
			),
			line: 'Main follows its Rules for new downloads and uploads, not these switches.'
		},
		{
			when: 'only new downloads are organized',
			given: rules({ automatic_drop_imports: false }),
			line: 'Main follows its Rules for new downloads. The import folder and uploads use these switches.'
		},
		{
			when: 'only the import folder and uploads are organized',
			given: rules({ automatic_acquisitions: false }),
			line: 'Main follows its Rules for the import folder and uploads. New downloads use these switches.'
		}
	])('$when', ({ folder = automatic, given, stale = [], line }) => {
		const decision = decideImport(folder, given, stale);
		const { lead, detail } = importSwitchesLine(folder.label, decision);
		expect(detail ? `${lead} ${detail}` : lead).toBe(line);
	});

	it('names who decides each arrival', () => {
		expect(decideImport(automatic, rules({ automatic_drop_imports: false }), [])).toEqual({
			downloads: 'rules',
			uploads: 'switches',
			why: null,
			naming: 'rules'
		});
	});
});
