import { describe, expect, it } from 'vitest';
import { formatArgv, parseArgv, programHasWhitespace, splitShellWords } from './argv.ts';

describe('argv text boxes', () => {
	it('splits one line on whitespace', () => {
		expect(parseArgv('npm run migrations:run:prod')).toEqual({
			argv: ['npm', 'run', 'migrations:run:prod'],
			error: null,
			mode: 'split'
		});
		expect(parseArgv('  ./api \t migrate  ').argv).toEqual(['./api', 'migrate']);
		expect(parseArgv('').argv).toEqual([]);
		expect(parseArgv('\n  \n').argv).toEqual([]);
	});

	it('keeps quoted spaces, escapes and empty arguments', () => {
		expect(splitShellWords(`sh -c 'exec server --password "$PASSWORD"'`).argv).toEqual([
			'sh',
			'-c',
			'exec server --password "$PASSWORD"'
		]);
		expect(splitShellWords(`echo "a \\"b\\" \\\\ c" d\\ e ''`).argv).toEqual(['echo', 'a "b" \\ c', 'd e', '']);
		expect(splitShellWords(`a"b c"d`).argv).toEqual(['ab cd']);
		expect(splitShellWords('echo $HOME * ~').argv).toEqual(['echo', '$HOME', '*', '~']);
	});

	it('reports an unclosed quote', () => {
		expect(parseArgv(`sh -c 'echo`).error).toBe('unclosedQuote');
		expect(parseArgv('say "hi').error).toBe('unclosedQuote');
	});

	it('keeps one argument per line when there are several lines', () => {
		expect(parseArgv('./api\nmigrate --to latest\n\n')).toEqual({
			argv: ['./api', 'migrate --to latest'],
			error: null,
			mode: 'lines'
		});
	});

	it('formats an argv as a line that reads back as the same argv', () => {
		const cases = [
			['./api', 'migrate'],
			['sh', '-c', `exec server --password "$PASSWORD"`],
			['echo', "it's", '', 'a\\b', 'tab\there'],
			['npm', 'run', 'migrations:run:prod', '--', '--flag=1']
		];
		for (const argv of cases) expect(parseArgv(formatArgv(argv)).argv).toEqual(argv);
		expect(formatArgv(['./api', 'migrate'])).toBe('./api migrate');
		expect(formatArgv(null)).toBe('');
	});

	it('flags a program that contains whitespace', () => {
		expect(programHasWhitespace(['npm run x'])).toBe(true);
		expect(programHasWhitespace(['npm', 'run x'])).toBe(false);
		expect(programHasWhitespace([])).toBe(false);
	});
});
