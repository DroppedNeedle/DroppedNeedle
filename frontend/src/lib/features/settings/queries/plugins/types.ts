import type { components } from '$lib/api/v3/openapi';
// Plugin wire types come from the generated contract.

export type PluginInfo = components['schemas']['PluginInfo'];

export type PluginFileView = components['schemas']['PluginFileView'];

export type PluginFilesPage = components['schemas']['Page_PluginFileView'];
