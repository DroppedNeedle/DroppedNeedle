import { QueryClient, QueryObserver } from '@tanstack/svelte-query';
import { expect, it } from 'vitest';

import { watchAnswers } from './watchAnswers';

it('tells a reader of one key that the answer arrived, and nothing when a refresh brings the same', async () => {
	const client = new QueryClient();
	watchAnswers(client.getQueryCache());
	let answer!: (value: { n: number }) => void;
	const first = new Promise<{ n: number }>((resolve) => (answer = resolve));
	const observer = new QueryObserver(client, { queryKey: ['thing'], queryFn: () => first });
	const told: unknown[] = [];
	const stop = observer.subscribe((result) => told.push(result.data));
	// a page that has read only this key so far
	void observer.trackResult(observer.getCurrentResult()).isPlaceholderData;
	// the notice that the read began
	await new Promise((resolve) => setTimeout(resolve));
	told.length = 0;

	answer({ n: 7 });
	await expect.poll(() => observer.getCurrentResult().data).toEqual({ n: 7 });
	await new Promise((resolve) => setTimeout(resolve));
	expect(told).toEqual([{ n: 7 }]);

	for (let i = 0; i < 5; i += 1) await client.refetchQueries({ queryKey: ['thing'] });
	await new Promise((resolve) => setTimeout(resolve));
	expect(told).toHaveLength(1);
	stop();
	client.clear();
});
