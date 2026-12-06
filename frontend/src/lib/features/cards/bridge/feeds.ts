// Typed bridge stub for `dn.feed(slug)`. External named feeds are enabled once
// admin-configured feeds are wired in the feed proxy service.

import { CardBridgeError } from './errors';

export async function handleCardFeedRpc(_slug: string): Promise<never> {
	throw new CardBridgeError('unavailable', 'Named feeds for custom cards are not available yet.');
}
