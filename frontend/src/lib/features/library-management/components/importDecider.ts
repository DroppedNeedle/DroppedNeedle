// Who decides how a new album is written into a library folder: the import
// switches on Settings > Library, or the folder's Rules here. It follows the
// import's own choice (`try_plan_single_pass` in
// server/library/src/import/mod.rs): Rules decide only for a folder that is
// identified automatically, that DroppedNeedle organizes, whose trigger for
// that arrival is on, and whose Rules were reviewed and turned on. New
// downloads and the import folder with uploads have a trigger each. Rules
// that neither rename nor move leave the naming script placing the files.
// Rarer cases decided at import time (an edition change, an album joining
// one already there) still use the switches.
import type { LibraryManagementSettings } from '../queries/types';

type Decider = 'rules' | 'switches';

export interface ImportDecision {
	downloads: Decider;
	/** The import folder and uploads. */
	uploads: Decider;
	/** Why the switches decide both, or null. */
	why: 'not-automatic' | 'not-organized' | 'triggers-off' | 'waiting' | null;
	/** Who places the files where Rules decide: the Rules, or the naming script. */
	naming: 'rules' | 'script';
}

type Rules = Pick<
	LibraryManagementSettings,
	'root_assignments' | 'profiles' | 'default_profile_id'
>;

const switches = (why: ImportDecision['why']): ImportDecision => ({
	downloads: 'switches',
	uploads: 'switches',
	why,
	naming: 'script'
});

/** `staleRootIds`: folders whose Rules wait for a review (activation health). */
export function decideImport(
	folder: { id: string; policy: string },
	rules: Rules,
	staleRootIds: readonly string[]
): ImportDecision {
	if (folder.policy !== 'automatic') return switches('not-automatic');
	// No stored assignment means organized, every trigger off (`root_assignment`
	// in server/library/src/management/profile.rs).
	const assignment = rules.root_assignments.find((item) => item.root_id === folder.id);
	if (!assignment) return switches('triggers-off');
	if (!assignment.enabled) return switches('not-organized');
	if (!assignment.automatic_acquisitions && !assignment.automatic_drop_imports) {
		return switches('triggers-off');
	}
	if (staleRootIds.includes(folder.id)) return switches('waiting');
	const profileId = assignment.profile_id ?? rules.default_profile_id;
	const organization = rules.profiles.find((profile) => profile.id === profileId)?.organization;
	const rename = assignment.overrides?.rename_enabled ?? organization?.rename_enabled ?? false;
	const move = assignment.overrides?.move_enabled ?? organization?.move_enabled ?? false;
	return {
		downloads: assignment.automatic_acquisitions ? 'rules' : 'switches',
		uploads: assignment.automatic_drop_imports ? 'rules' : 'switches',
		why: null,
		naming: rename || move ? 'rules' : 'script'
	};
}

/** What Settings > Library's import switches say about one folder. */
export function importSwitchesLine(
	label: string,
	decision: ImportDecision
): { lead: string; detail: string } {
	const naming =
		decision.naming === 'script'
			? " Its Rules don't rename or move, so File naming still places the files."
			: '';
	if (decision.downloads === 'rules' && decision.uploads === 'rules') {
		return {
			lead: `${label} follows its Rules for new downloads and uploads, not these switches.`,
			detail: naming.trim()
		};
	}
	if (decision.downloads === 'rules') {
		return {
			lead: `${label} follows its Rules for new downloads.`,
			detail: `The import folder and uploads use these switches.${naming}`
		};
	}
	if (decision.uploads === 'rules') {
		return {
			lead: `${label} follows its Rules for the import folder and uploads.`,
			detail: `New downloads use these switches.${naming}`
		};
	}
	switch (decision.why) {
		case 'not-automatic':
			return {
				lead: `${label} uses these switches.`,
				detail: "It isn't identified automatically, so its Rules don't apply."
			};
		case 'not-organized':
			return {
				lead: `${label} uses these switches.`,
				detail:
					"DroppedNeedle doesn't organize it. Turn that on in Rules and its Rules decide instead."
			};
		case 'triggers-off':
			return {
				lead: `${label} uses these switches.`,
				detail: 'Automatic organizing is off for it. Turn that on and its Rules decide instead.'
			};
		default:
			return {
				lead: `${label} uses these switches until its Rules are reviewed and turned on.`,
				detail: ''
			};
	}
}

/** What a folder's Rules say about who decides, after the folder's name. */
export function importRulesLine(decision: ImportDecision): string {
	const { downloads, uploads } = decision;
	if (downloads === 'rules' && uploads === 'rules') {
		return decision.naming === 'script'
			? 'these rules decide new downloads and uploads; the import naming script places the files.'
			: 'these rules decide new downloads and uploads.';
	}
	if (downloads === 'rules')
		return 'these rules decide new downloads; the import switches decide uploads.';
	if (uploads === 'rules')
		return 'these rules decide uploads; the import switches decide new downloads.';
	switch (decision.why) {
		case 'not-automatic':
			return "the import switches decide: it isn't identified automatically.";
		case 'not-organized':
			return 'the import switches decide until you let DroppedNeedle organize it.';
		case 'triggers-off':
			return 'the import switches decide until automatic organizing is on.';
		default:
			return 'the import switches decide until these rules are reviewed and turned on.';
	}
}
