// The message catalogs: one English and one Spanish entry per key, gathered
// from the area modules in `messages/`. Keys are `<area>.<name>`; plural
// messages have `.one` and `.other` variants (see `tn`).

import * as backups from './messages/backups.ts';
import * as catalog from './messages/catalog.ts';
import * as compose from './messages/compose.ts';
import * as common from './messages/common.ts';
import * as git from './messages/git.ts';
import * as operations from './messages/operations.ts';
import * as shell from './messages/shell.ts';
import * as updates from './messages/updates.ts';
import * as workloads from './messages/workloads.ts';
import type { Locale, Translation } from './types.ts';

/** The area modules, for the catalog tests (duplicate keys). */
export const AREAS = { common, shell, workloads, catalog, compose, operations, updates, git, backups } as const;

export const en = {
	...common.en,
	...shell.en,
	...workloads.en,
	...catalog.en,
	...compose.en,
	...operations.en,
	...updates.en,
	...git.en,
	...backups.en
} as const;

export type MessageKey = keyof typeof en;

export const es: Translation<typeof en> = {
	...common.es,
	...shell.es,
	...workloads.es,
	...catalog.es,
	...compose.es,
	...operations.es,
	...updates.es,
	...git.es,
	...backups.es
};

export const CATALOGS: Record<Locale, Translation<typeof en>> = { en, es };
