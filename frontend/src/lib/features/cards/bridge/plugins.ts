// Typed bridge stub for `dn.plugin.{get,post,delete}`. Plugin card-callable
// route opt-in is enabled when publisher plugins register `card_callable` routes.

import { CardBridgeError } from './errors';

export interface PluginRpcRequest {
	plugin: string;
	method: 'GET' | 'POST' | 'DELETE';
	path: string;
	query?: Record<string, string | number | boolean>;
	body?: unknown;
}

export async function handleCardPluginRpc(_req: PluginRpcRequest): Promise<never> {
	throw new CardBridgeError('unavailable', 'Plugin routes for custom cards are not available yet.');
}
