import { createUserChoice } from '$lib/stores/userChoice.svelte';

const dismissedChoice = createUserChoice<string[]>({
	keyPrefix: 'droppedneedle-dismissed-prompts',
	fallback: [],
	parse: (raw) => {
		if (!raw) return [];
		const parsed: unknown = JSON.parse(raw);
		return Array.isArray(parsed)
			? parsed.filter((item): item is string => typeof item === 'string')
			: [];
	}
});

export function isDismissed(service: string): boolean {
	return dismissedChoice.value.includes(service);
}

export function dismiss(service: string): void {
	const current = dismissedChoice.value;
	if (current.includes(service)) return;
	dismissedChoice.set([...current, service]);
}
