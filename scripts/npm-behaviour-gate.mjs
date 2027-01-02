// Binding behaviour gate: errors and absent values as a JS caller sees them.
//
// An import-only smoke test proves the package loads, not that any binding
// answers with the documented shape. The host-target tests never build a JS
// `Error` and serialize with serde_json, so what is only observable against
// the built package is whether a refusal arrives as an `Error` carrying
// `code` and its fields, and an absent value as `null` rather than
// `undefined` or `NaN`.
//
//   PKG_NAME=<package-name> node scripts/npm-behaviour-gate.mjs
//
// Run it from a directory where the package is installed -- the publish
// workflow's smoke directory, or any directory with a local build under
// node_modules. The package is resolved from the working directory, not from
// this file. The publish workflow runs it after the README examples and before
// `npm publish`; keeping the assertions in a file rather than in the workflow
// means the same checks can run against a local build before the push that
// publishes, so an assertion the engine no longer satisfies is found there.

import { createRequire } from 'node:module'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'

const pkg = process.env.PKG_NAME
if (!pkg) {
  console.error('usage: PKG_NAME=<package-name> node npm-behaviour-gate.mjs')
  process.exit(2)
}
const requireFromCwd = createRequire(join(process.cwd(), 'noop.js'))
const m = await import(pathToFileURL(requireFromCwd.resolve(pkg)).href)
let checks = 0
const ok = (c, msg) => { checks++; if (!c) throw new Error(msg) }
const refusal = (f) => { try { f() } catch (e) { return e } return null }


const isRefusal = (e, code) => e instanceof Error && e.code === code && typeof e.message === 'string' && e.message.length > 0
const show = (e) => `${JSON.stringify(e)} ${e}`
// Every answer is made of plain objects and arrays: a `Map` anywhere in it has
// no properties to read, whatever the declared type says.
const plain = (v) => v === null || typeof v !== 'object' ||
  (Array.isArray(v) ? v.every(plain) : Object.getPrototypeOf(v) === Object.prototype && Object.values(v).every(plain))

const jobs = [
  { id: 'long', processing_time: 10, due_date: 30 },
  { id: 'urgent', processing_time: 1, due_date: 1 },
]

// run_schedule
const run = m.run_schedule({ jobs, config: { rule: 'FCFS' } })
ok(plain(run) && run.schedule.map((s) => s.id).join() === 'long,urgent' && run.schedule[1].start === 10 &&
  run.schedule[1].tardiness === 10 && run.makespan === 11 && run.total_tardiness === 10 &&
  run.machine_utilization[0].utilization === 1, `run_schedule: FCFS: ${JSON.stringify(run)}`)
ok(m.run_schedule({ jobs }).schedule[0].id === 'urgent', 'run_schedule: config left out')

// search_schedule: the answer is an object whose fields can be read.
const found = m.search_schedule({ jobs, config: { rule: 'FCFS' } }, { seed: 7, tardiness_weight: 1 })
ok(plain(found) && found.dispatching_cost === 10 && found.cost === 0 && found.total_tardiness === 0 &&
  found.schedule[0].id === 'urgent' && typeof found.generations === 'number' && typeof found.stop_reason === 'string',
  `search_schedule: the urgent job first: ${JSON.stringify(found)} (plain object: ${plain(found)})`)
const again = m.search_schedule({ jobs, config: { rule: 'FCFS' } }, { seed: 7, tardiness_weight: 1 })
ok(JSON.stringify(again.schedule) === JSON.stringify(found.schedule), 'search_schedule: the same seed gives the same schedule')
const plainSearch = m.search_schedule({ jobs, config: { rule: 'FCFS' } })
ok(plain(plainSearch) && plainSearch.cost === 11 && plainSearch.dispatching_cost === 11,
  `search_schedule: the search settings left out (makespan alone): ${JSON.stringify(plainSearch)}`)
const patient = m.search_schedule({ jobs, config: { rule: 'FCFS' } }, { seed: 1, stagnation_limit: 0, max_generations: 5 })
ok(patient.stop_reason === 'iteration_limit' && patient.generations === 5,
  `search_schedule: stagnation_limit 0 runs to max_generations: ${JSON.stringify(patient)}`)

// The rule table names what each rule reads.
const rules = m.available_rules()
ok(plain(rules) && rules.filter((r) => r.reads.includes('atc_k')).map((r) => r.name).join() === 'ATC',
  `available_rules: ${JSON.stringify(rules)}`)

// Job shop: solve, then check what was solved.
const problem = {
  jobs: [
    { id: 'J1', operations: [{ machine: 'M1', processing_time: 3 }, { machine: 'M2', processing_time: 2 }] },
    { id: 'J2', operations: [{ machine: 'M2', processing_time: 4 }, { machine: 'M1', processing_time: 1 }] },
  ],
  ga_config: { seed: 1 },
}
const answer = m.solve_jobshop(problem)
ok(plain(answer) && answer.schedule.length === 4 && answer.makespan === 6 && answer.jobs.length === 2 &&
  typeof answer.stop_reason === 'string', `solve_jobshop: ${JSON.stringify(answer).slice(0, 400)}`)
const plan = { schedule: answer.schedule, makespan: answer.makespan }
let check = m.check_jobshop({ problem, solution: plan })
ok(plain(check) && check.feasible === true && check.violations.length === 0, `check_jobshop: the solver's own plan: ${JSON.stringify(check)}`)
plan.schedule[0].end = plan.schedule[0].start + 1
check = m.check_jobshop({ problem, solution: plan })
ok(check.feasible === false && check.violations.some((v) => v.code === 'duration_too_short'),
  `check_jobshop: a step cut short is a result, not an error: ${JSON.stringify(check)}`)

// A refusal is an Error carrying `code` and the fields behind it.
let e = refusal(() => m.run_schedule({ jobs, config: { rule: 'XYZ' } }))
ok(isRefusal(e, 'unknown_option') && e.parameter === 'config.rule' && e.got === 'XYZ' && e.expected.includes('FCFS'), `an unknown rule: ${show(e)}`)
for (const got of [-1, 0]) {
  e = refusal(() => m.run_schedule({ jobs, config: { rule: 'FCFS', num_machines: got } }))
  ok(isRefusal(e, 'parameter_out_of_range') && e.parameter === 'config.num_machines' && e.min === 1 && e.max === null && e.got === got,
    `num_machines ${got}: ${show(e)}`)
}
e = refusal(() => m.run_schedule({ jobs, config: { rule: 'FCFS', num_machines: 2.5 } }))
ok(isRefusal(e, 'malformed_input') && e.parameter === 'config.num_machines', `num_machines 2.5: ${show(e)}`)
e = refusal(() => m.run_schedule({ jobs, config: { rule: 'FCFS', atc_k: 2 } }))
ok(isRefusal(e, 'invalid_option') && e.parameter === 'config.atc_k' && e.rule === 'FCFS', `atc_k with a rule that does not read it: ${show(e)}`)
// An open bound is carried as an exclusive bound, with the closed one null.
e = refusal(() => m.run_schedule({ jobs: [{ id: 'a', processing_time: 1, weight: 0 }], config: { rule: 'WSPT' } }))
ok(isRefusal(e, 'parameter_out_of_range') && e.parameter === 'weight' && e.min === null && e.exclusive_min === 0 &&
  e.got === 0 && e.id === 'a' && e.index === 0, `weight 0: ${show(e)}`)
e = refusal(() => m.run_schedule({ jobs: [{ id: 'a', processing_time: NaN }], config: { rule: 'FCFS' } }))
ok(isRefusal(e, 'value_not_finite') && e.parameter === 'jobs[0].processing_time', `a NaN time: ${show(e)}`)
for (const [value, code] of [[NaN, 'value_not_finite'], [null, 'malformed_input']]) {
  e = refusal(() => m.search_schedule({ jobs }, { tardiness_weight: value }))
  ok(isRefusal(e, code) && e.parameter === 'search.tardiness_weight', `search tardiness_weight ${value}: ${show(e)}`)
}
e = refusal(() => m.run_schedule({ jobs: [{ id: 'a', processing_time: null }], config: { rule: 'FCFS' } }))
ok(isRefusal(e, 'malformed_input') && e.parameter === 'jobs[0].processing_time', `a null time is not read as 0: ${show(e)}`)
e = refusal(() => m.run_schedule({ jobs: [{ id: 'a', processing_time: 1 }, { id: 'a', processing_time: 2 }], config: { rule: 'FCFS' } }))
ok(isRefusal(e, 'duplicate_id') && e.entity === 'job' && e.id === 'a' && e.first === 0 && e.second === 1, `a repeated job id: ${show(e)}`)
// An array is not read as an object whose fields come in order.
e = refusal(() => m.run_schedule([jobs]))
ok(isRefusal(e, 'malformed_input'), `an array as a request: ${show(e)}`)
e = refusal(() => m.run_schedule({ jobs: [['a', 5]] }))
ok(isRefusal(e, 'malformed_input') && e.parameter === 'jobs' && e.index === 0, `an array as a job: ${show(e)}`)
e = refusal(() => m.run_schedule(JSON.stringify({ jobs })))
ok(isRefusal(e, 'malformed_input'), `a JSON string: ${show(e)}`)
e = refusal(() => m.run_schedule({ jobs, config: { rule: 'FCFS', no_such_option: 1 } }))
ok(isRefusal(e, 'malformed_input'), `an unknown key: ${show(e)}`)
e = refusal(() => m.search_schedule({ jobs, config: { rule: 'FCFS' } }, { seed: -1 }))
ok(isRefusal(e, 'parameter_out_of_range') && e.parameter === 'search.seed' && e.min === 0 && e.got === -1, `seed -1: ${show(e)}`)
e = refusal(() => m.solve_jobshop({ jobs: [{ id: 'J1', operations: [{ processing_time: 3 }] }] }))
ok(isRefusal(e, 'no_machines'), `an operation with no machine: ${show(e)}`)
e = refusal(() => m.check_jobshop({ problem, solution: answer }))
ok(isRefusal(e, 'malformed_input') && e.parameter === 'solution.fitness',
  `check_jobshop takes { schedule, makespan }, not the whole answer: ${show(e)}`)

// A minimum time lag between two operations of a job, in the plan and in the check.
const dried = { jobs: [{ id: 'J1', operations: [
  { machine: 'M1', processing_time: 10 }, { machine: 'M2', processing_time: 2, min_lag: 4 }] }],
  ga_config: { population_size: 10, max_generations: 5, seed: 3 } }
const packed = m.solve_jobshop(dried)
ok(plain(packed) && packed.makespan === 16, `solve_jobshop: min_lag holds the next operation back: ${JSON.stringify(packed)}`)
const step = (operation, machine, start, end) => ({ job_id: 'J1', operation, machine, start, end })
check = m.check_jobshop({ problem: dried, solution: { schedule: [step(1, 'M1', 0, 10), step(2, 'M2', 13, 15)] } })
ok(check.feasible === false && check.violations[0].code === 'precedence_violation',
  `check_jobshop: a start before the lag has passed: ${JSON.stringify(check)}`)
e = refusal(() => m.solve_jobshop({ jobs: [{ id: 'J1', operations: [{ machine: 'M1', processing_time: 1, min_lag: 1 }] }] }))
ok(isRefusal(e, 'invalid_option') && e.parameter === 'min_lag' && e.activity === 'J1_1', `min_lag on a first operation: ${show(e)}`)

// Tasks on resources as they are: a shift, changeovers, a search, and the check of the answer.
const paint = (id, category) => ({ id, category, operations: [{ processing_time: 40, requires: [{ type: 'Painter' }] }] })
const plant = {
  tasks: [paint('A', 'red'), paint('B', 'blue'), paint('C', 'red')],
  resources: [{ id: 'P1', type: 'Painter', calendar: { time_windows: [{ start: 0, end: 100 }, { start: 200, end: 400 }] },
    changeover: { default_time: 30, initial_time: 5 } }],
  rule: 'FCFS',
}
const ruled = m.schedule_tasks(plant)
ok(plain(ruled) && ruled.schedule.length === 3 && ruled.schedule[0].setup === 5 && ruled.search === undefined &&
  ruled.unplaced.length === 0, `schedule_tasks: the rule alone: ${JSON.stringify(ruled)}`)
const ordered = m.schedule_tasks({ ...plant, search: { seed: 1 } })
ok(plain(ordered) && ordered.makespan === 270 && ordered.search.cost === 270 && ordered.search.dispatching_cost >= 270 &&
  ordered.tasks.map((t) => t.completion).join() === '45,270,85', `schedule_tasks: both reds in one shift: ${JSON.stringify(ordered)}`)
const own = { schedule: ordered.schedule, waits: ordered.waits, makespan: ordered.makespan }
check = m.check_tasks({ problem: plant, solution: own })
ok(plain(check) && check.feasible === true && check.violations.length === 0, `check_tasks: its own plan: ${JSON.stringify(check)}`)
const blue = own.schedule.find((r) => r.task_id === 'B')
Object.assign(blue, { setup: 0, end: 240 })
check = m.check_tasks({ problem: plant, solution: { schedule: own.schedule } })
ok(check.feasible === false && check.violations.map((v) => v.code).join() === 'setup_too_short',
  `check_tasks: a changeover left out: ${JSON.stringify(check)}`)
const never = m.schedule_tasks({ ...plant, tasks: [{ id: 'X', operations: [{ processing_time: 500, requires: [{ type: 'Painter' }] }] }] })
ok(never.unplaced.join() === 'X_1' && never.tasks[0].completion === undefined, `schedule_tasks: no shift is long enough: ${JSON.stringify(never)}`)
e = refusal(() => m.schedule_tasks({ ...plant, resources: [{ ...plant.resources[0], changeover: { times: [{ from: 'red', to: 'blue', time: -1 }] } }] }))
ok(isRefusal(e, 'parameter_out_of_range') && e.parameter === 'changeover.times' && e.resource === 'P1' && e.got === -1, `a negative changeover: ${show(e)}`)
e = refusal(() => m.schedule_tasks({ ...plant, tasks: [{ id: 'X', operations: [{ processing_time: 1, requires: [{}] }] }] }))
ok(isRefusal(e, 'empty_input') && e.parameter === 'tasks[0].operations[0].requires[0].candidates', `a requirement of nothing: ${show(e)}`)
e = refusal(() => m.schedule_tasks({ ...plant, tasks: [{ id: 'X', operations: [{ processing_time: null }] }] }))
ok(isRefusal(e, 'malformed_input') && e.parameter === 'tasks[0].operations[0].processing_time', `a null time: ${show(e)}`)

// The catalogue lists every code seen above.
const catalogue = m.codes()
ok(plain(catalogue), 'codes(): plain objects')
const refusals = new Set(catalogue.refusals.map((r) => r.code))
for (const code of ['unknown_option', 'parameter_out_of_range', 'malformed_input', 'invalid_option', 'value_not_finite',
  'duplicate_id', 'no_machines', 'internal']) {
  ok(refusals.has(code), `codes() lists the refusal ${code}`)
}
const short = catalogue.violations.find((v) => v.code === 'duration_too_short')
ok(short && short.checkers.includes('check_jobshop'), `codes() lists the violation duration_too_short: ${JSON.stringify(short)}`)

console.log(`behaviour gate: ok (${checks} checks)`)
