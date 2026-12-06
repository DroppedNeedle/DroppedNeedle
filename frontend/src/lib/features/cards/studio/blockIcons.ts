// Shared Lucide icon mapping for the Card Studio blocks, used by both
// the Add block picker and the right-hand Hierarchy Inspector so each
// block kind reads at a glance.
import {
	AlignLeft,
	Code,
	Disc3,
	Gauge,
	Hash,
	Heading,
	Image,
	ListMusic,
	Minus,
	MousePointerClick,
	Tag,
	Ticket,
	Type
} from 'lucide-svelte';
import type { KitIcon } from '$lib/ui/Button.svelte';
import type { VisualBlockKind } from '../visual/document';

export const BLOCK_ICONS: Record<VisualBlockKind, KitIcon> = {
	kicker: Type,
	headline: Heading,
	note: AlignLeft,
	figure: Hash,
	meter: Gauge,
	tags: Tag,
	cover: Image,
	shelf: ListMusic,
	now_playing: Disc3,
	gig: Ticket,
	buttons: MousePointerClick,
	rule: Minus,
	custom: Code
};
