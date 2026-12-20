// Imports are from the temporary, pinned copy oracle.py creates.
import { edgeCases, randomCases, hex, type Case } from "./tests/tla/drivers/fuzzy_match/cases.ts";
import { floorListings, randomListings } from "./tests/tla/drivers/fuzzy_match/mutations.ts";
import { atoms, atomFields, utf8, utf8SequenceLength, type Field } from "./tests/tla/drivers/fuzzy_match/lib.ts";
import { match, listing } from "./tests/tla/drivers/fuzzy_match/oracle.ts";
import { MODEL_IDS, MODEL_QUERIES, SKILLS, SKILL_QUERIES } from "./tests/tla/drivers/fuzzy_match/binary.ts";

const fields = (fs: Field[]) => fs.map(f => (f.kind === "name" ? "n" : "t") + hex(f.bytes)).join(",");
function single(c: Case) {
  const answer = match(atoms(c.query), atomFields(c.fields));
  if (c.expect && (c.expect.tier !== answer.tier || (c.expect.field ?? -1) !== answer.field - 1))
    throw Error(c.id);
  console.log([c.id, hex(c.query), answer.tier + "." + (answer.field - 1), fields(c.fields)].join("\t"));
}

function list(items: Field[][], query: Uint8Array, mode: "ranked" | "filtered") {
  const expected = listing(items.map(atomFields), atoms(query), mode).map(i => i - 1);
  console.log([mode, hex(query), expected.join(","), ...items.map(fields)].join("\t"));
}

// The verifier's seed, oracle cases, differential inputs, laws and large-byte
// stress set. Also check every character prefix, including punctuation.
const seed = 20261028;
for (const c of edgeCases()) single(c);
for (const [offset, n, bytes] of [[0, 1500, 48], [7, 20000, 64], [11, 3000, 48], [14, 400, 4096]]) {
  for (const c of randomCases(seed + offset, n, bytes)) {
    single(c);
    if (offset !== 11) continue;
    for (let i = 0; i < c.query.length;) {
      i += utf8SequenceLength(c.query, i) || 1;
      single({ ...c, id: c.id + "-prefix-" + i, query: c.query.slice(0, i) });
    }
    single({ ...c, id: c.id + "-uppercase", query: c.query.map(b => b >= 97 && b <= 122 ? b - 32 : b) });
  }
}
const cases = randomCases(seed + 19, 3000, 32);
for (const row of [...floorListings(cases, 400), ...randomListings(cases)])
  list(row.items, row.query, row.mode);

// Replay binary.ts's model and skill inputs as pure matcher calls. Use a
// synthetic root in place of the random test HOME. This tests no popup.
const name = (s: string): Field => ({ kind: "name", bytes: utf8(s) });
const text = (s: string): Field => ({ kind: "text", bytes: utf8(s) });
const models = MODEL_IDS.map(id => [name(id), name(id.slice(id.lastIndexOf("/") + 1))]);
const skills = SKILLS.map(s => [
  name(s.name), text(s.description), text(s.label), text(`/fixture/${s.root}/skills/${s.dir}/SKILL.md`),
]);
for (const q of MODEL_QUERIES) list(models, utf8(q), "ranked");
for (const q of SKILL_QUERIES) list(skills, utf8(q), "ranked");
