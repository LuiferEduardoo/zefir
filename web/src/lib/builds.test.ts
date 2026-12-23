import { describe, expect, it } from 'vitest';
import {
	anyBuildRunning,
	buildDuration,
	buildTone,
	commitSubject,
	commitUrl,
	isBuildTerminal,
	parseBuildEnd,
	parseBuildLine,
	repositoryUrl
} from './builds.ts';

describe('build status', () => {
	it('maps every status to a tone', () => {
		expect(buildTone('succeeded')).toBe('success');
		expect(buildTone('failed')).toBe('danger');
		expect(buildTone('cancelled')).toBe('neutral');
		expect(buildTone('queued')).toBe('info');
		expect(buildTone('fetching')).toBe('info');
		expect(buildTone('building')).toBe('info');
	});

	it('knows which builds are over', () => {
		expect(isBuildTerminal('succeeded')).toBe(true);
		expect(isBuildTerminal('failed')).toBe(true);
		expect(isBuildTerminal('cancelled')).toBe(true);
		expect(isBuildTerminal('building')).toBe(false);
		expect(anyBuildRunning([{ status: 'failed' }, { status: 'queued' }])).toBe(true);
		expect(anyBuildRunning([{ status: 'failed' }])).toBe(false);
		expect(anyBuildRunning([])).toBe(false);
	});

	it('measures a build from its start', () => {
		expect(buildDuration({ started_at: null, finished_at: null }, 10)).toBeNull();
		expect(buildDuration({ started_at: 1000, finished_at: 4000 }, 9000)).toBe(3000);
		expect(buildDuration({ started_at: 1000, finished_at: null }, 9000)).toBe(8000);
	});
});

describe('build log events', () => {
	it('parses the end event, tolerating malformed fields', () => {
		expect(parseBuildEnd('{"status":"succeeded","error":null,"rollout_id":"r1"}')).toEqual({
			status: 'succeeded',
			error: null,
			rollout_id: 'r1'
		});
		expect(parseBuildEnd('{"status":"failed","error":"exit 1"}')).toEqual({
			status: 'failed',
			error: 'exit 1',
			rollout_id: null
		});
		expect(parseBuildEnd('{"status":"weird"}').status).toBeNull();
		expect(parseBuildEnd('nope')).toEqual({ status: null, error: null, rollout_id: null });
	});

	it('parses log lines', () => {
		expect(parseBuildLine('{"line":"#3 [2/5] RUN npm ci"}')).toBe('#3 [2/5] RUN npm ci');
		expect(parseBuildLine('{"line":""}')).toBe('');
		expect(parseBuildLine('{"text":"x"}')).toBeNull();
		expect(parseBuildLine('garbage')).toBeNull();
	});
});

describe('commits', () => {
	it('keeps the first line of a message', () => {
		expect(commitSubject('feat: login\n\nLong body')).toBe('feat: login');
		expect(commitSubject('fix: crlf\r\nbody')).toBe('fix: crlf');
		expect(commitSubject(null)).toBe('');
	});

	it('links repositories and commits on GitHub', () => {
		expect(repositoryUrl('acme/web')).toBe('https://github.com/acme/web');
		expect(commitUrl('acme/web', 'abc123')).toBe('https://github.com/acme/web/commit/abc123');
	});
});
