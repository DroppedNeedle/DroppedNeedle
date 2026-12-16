// What a path rule matches, in plain words: each preset is a condition
// written once here, so a rule can target a release type without anyone
// typing the expression. A saved condition reads back as its preset when
// it is one (older spellings included) and as Custom otherwise, untouched.
// Below them, how a naming-rules preview answer lines up with the rules as
// they are now.

import type {
	ExampleAlbum,
	NamingRulePreviewFault
} from '$lib/features/library-management/queries/types';

export type PathRulePresetId =
	| 'single_or_ep'
	| 'single'
	| 'ep'
	| 'live'
	| 'demo'
	| 'soundtrack'
	| 'compilation'
	| 'multi_disc'
	| 'custom';

export interface PathRulePreset {
	id: PathRulePresetId;
	/** What the Match select calls it. */
	match: string;
	/** A new rule's name. */
	label: string;
	condition: string;
	/** A new rule's path template. */
	template: string;
	/** The example albums this preset is for, to tell when it is never reached. */
	examples: ExampleAlbum[];
	/** Older conditions that mean the same. */
	aliases?: string[];
}

const YEAR = '{conditional(is_empty(year), "", concat(" (", year, ")"))}';
const FILE = '{track:02d} - {title}.{ext}';
const inArtistFolder = (folder: string) => `{albumartist}/${folder}/{album}${YEAR}/${FILE}`;

export const PATH_RULE_PRESETS: PathRulePreset[] = [
	{
		id: 'single_or_ep',
		match: 'Single or EP',
		label: 'Singles and EPs',
		condition: 'or(equals(primary_release_type, "Single"), equals(primary_release_type, "EP"))',
		template: inArtistFolder('{display_release_type}s'),
		examples: ['single', 'ep']
	},
	{
		id: 'single',
		match: 'Single',
		label: 'Singles',
		condition: 'equals(primary_release_type, "Single")',
		template: inArtistFolder('Singles'),
		examples: ['single']
	},
	{
		id: 'ep',
		match: 'EP',
		label: 'EPs',
		condition: 'equals(primary_release_type, "EP")',
		template: inArtistFolder('EPs'),
		examples: ['ep']
	},
	{
		id: 'live',
		match: 'Live album',
		label: 'Live albums',
		condition: 'contains(secondary_release_types, "Live")',
		template: inArtistFolder('Live'),
		examples: ['live'],
		aliases: ['contains(release_type, "live")']
	},
	{
		id: 'demo',
		match: 'Demo',
		label: 'Demos',
		condition: 'contains(secondary_release_types, "Demo")',
		template: inArtistFolder('Demos'),
		examples: ['demo'],
		aliases: ['contains(release_type, "demo")']
	},
	{
		id: 'soundtrack',
		match: 'Soundtrack',
		label: 'Soundtracks',
		condition: 'contains(secondary_release_types, "Soundtrack")',
		template: `Soundtracks/{album}${YEAR}/${FILE}`,
		examples: ['soundtrack'],
		aliases: ['contains(release_type, "soundtrack")']
	},
	{
		id: 'compilation',
		match: 'Compilation',
		label: 'Compilations',
		condition: 'or(contains(secondary_release_types, "Compilation"), equals(compilation, "1"))',
		template: `Compilations/{album}${YEAR}/{track:02d} - {artist} - {title}.{ext}`,
		examples: ['compilation'],
		aliases: ['equals(compilation, "1")']
	},
	{
		id: 'multi_disc',
		match: 'Any multi-disc release',
		label: 'Multi-disc albums',
		condition: 'is_multi_disc',
		template: `{albumartist}/{album}${YEAR}/Disc {disc:02d}/${FILE}`,
		examples: ['two_discs', 'live'],
		aliases: ['not(equals(total_discs, "1"))']
	},
	{
		id: 'custom',
		match: 'Custom expression',
		label: 'Custom rule',
		condition: 'not(is_empty(album))',
		template: `{albumartist}/{album}${YEAR}/${FILE}`,
		examples: []
	}
];

export const PRESET_BY_ID = Object.fromEntries(
	PATH_RULE_PRESETS.map((preset) => [preset.id, preset])
) as Record<PathRulePresetId, PathRulePreset>;

/** The condition without the spaces outside its quotes. */
function squeezed(condition: string): string {
	let out = '';
	let quote: string | null = null;
	for (const char of condition) {
		if (quote) {
			out += char;
			if (char === quote) quote = null;
		} else if (char === '"' || char === "'") {
			quote = char;
			out += char;
		} else if (!/\s/.test(char)) {
			out += char;
		}
	}
	return out;
}

const BY_CONDITION = new Map(
	PATH_RULE_PRESETS.filter((preset) => preset.id !== 'custom').flatMap((preset) =>
		[preset.condition, ...(preset.aliases ?? [])].map(
			(condition) => [squeezed(condition), preset.id] as const
		)
	)
);

/** The preset a saved condition is, or `custom`. */
export function presetOf(condition: string): PathRulePresetId {
	return BY_CONDITION.get(squeezed(condition)) ?? 'custom';
}

/** Whether a rule's name is still the one a preset gave it. */
export function isPresetLabel(label: string): boolean {
	const trimmed = label.trim();
	return trimmed === '' || PATH_RULE_PRESETS.some((preset) => preset.label === trimmed);
}

/** Where the file name starts: after the last `/` outside braces. */
function fileNameStart(template: string): number {
	let depth = 0;
	let at = 0;
	for (let index = 0; index < template.length; index += 1) {
		const char = template[index];
		if (char === '{') depth += 1;
		else if (char === '}') depth = Math.max(depth - 1, 0);
		else if (char === '/' && depth === 0) at = index + 1;
	}
	return at;
}

export const DISC_FOLDER = '{default(medium_format, "Disc")} - {disc:02d}/';

/** A multi-disc layout to start from: `template` with a disc folder above the file. */
export function withDiscFolder(template: string): string {
	const at = fileNameStart(template);
	return template.slice(0, at) + DISC_FOLDER + template.slice(at);
}

export interface MatchedSample {
	sample: ExampleAlbum;
	/** The rule that took this example, by its place in the list now. */
	matched_rule_index?: number | null;
}

/**
 * For each rule, the first earlier rule that takes every example its preset
 * is for, so the rule is never reached for them; null when it is reached or
 * is a custom rule.
 */
export function shadowedBy(conditions: string[], samples: MatchedSample[]): (number | null)[] {
	const taken = new Map(samples.map((entry) => [entry.sample, entry.matched_rule_index ?? null]));
	return conditions.map((condition, index) => {
		const examples = PRESET_BY_ID[presetOf(condition)].examples;
		if (examples.length === 0) return null;
		const catchers = examples.map((example) => taken.get(example));
		if (catchers.some((catcher) => catcher === undefined || catcher === null || catcher >= index)) {
			return null;
		}
		return Math.min(...(catchers as number[]));
	});
}

/**
 * Where each rule a preview answered for sits in the list now, matched by
 * id: an answer can lag a reorder. Null for a rule that is gone or whose id
 * is not unique.
 */
export function placesNow(answeredIds: string[], currentIds: string[]): (number | null)[] {
	const unique = (ids: string[], id: string) => ids.indexOf(id) === ids.lastIndexOf(id);
	return answeredIds.map((id, index) => {
		if (currentIds[index] === id && answeredIds.length === currentIds.length) return index;
		if (!unique(answeredIds, id) || !unique(currentIds, id)) return null;
		const at = currentIds.indexOf(id);
		return at < 0 ? null : at;
	});
}

/** Each rule's faults from a preview answer, by its place now; null when it has none. */
export function faultsNow(
	ruleFaults: NamingRulePreviewFault[],
	currentIds: string[]
): (NamingRulePreviewFault | null)[] {
	const faults: (NamingRulePreviewFault | null)[] = currentIds.map(() => null);
	const places = placesNow(
		ruleFaults.map((fault) => fault.id),
		currentIds
	);
	ruleFaults.forEach((fault, index) => {
		const at = places[index];
		if (at !== null && (fault.condition_fault || fault.template_fault || fault.multi_disc_fault)) {
			faults[at] = fault;
		}
	});
	return faults;
}

/** The sentence naming the first rule with a fault, or null. */
export function firstFaultSentence(faults: (NamingRulePreviewFault | null)[]): string | null {
	const at = faults.findIndex(Boolean);
	const fault = faults[at];
	if (!fault) return null;
	const part = fault.condition_fault
		? 'condition'
		: fault.template_fault
			? 'path template'
			: 'multi-disc layout';
	return `Rule ${at + 1} has an error in its ${part}.`;
}
