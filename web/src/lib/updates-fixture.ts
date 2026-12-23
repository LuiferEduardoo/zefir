// An update status for the tests of the updates page and banner.

import type { UpdateStatus } from './api/types.ts';

/** A status with 0.3.0 available over 0.2.0, changed by `overrides`. */
export function status(overrides: Partial<UpdateStatus> = {}): UpdateStatus {
	return {
		current_version: '0.2.0',
		status: 'available',
		available: true,
		latest: {
			version: '0.3.0',
			name: 'Zefir 0.3.0',
			notes: '## Changes',
			url: 'https://github.com/LuiferEduardoo/zefir/releases/tag/v0.3.0',
			published_at: '2027-01-05T10:00:00Z',
			installable: true
		},
		checked_at: 1_767_225_600_000,
		check_error: null,
		check_enabled: true,
		settings: { mode: 'notify', window: { start: '03:00', end: '05:00' } },
		next_window_at: null,
		updater_installed: true,
		request: null,
		last_run: null,
		skipped_version: null,
		agents: [],
		agents_updating: false,
		...overrides
	};
}
