// @ts-check
// Prints the path of the single satchel_lib test binary from `cargo test --no-run --message-format=json`.
import { readFileSync } from 'node:fs';

const artifacts = readFileSync(process.argv[2], 'utf8').trim().split('\n').map((line) => JSON.parse(line));
const tests = artifacts.filter((item) => item.reason === 'compiler-artifact' && item.target.name === 'satchel_lib' && item.profile.test && item.executable);
if (tests.length !== 1) throw new Error('Expected one Satchel library test binary');
process.stdout.write(tests[0].executable);
