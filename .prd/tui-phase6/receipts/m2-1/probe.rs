mod matcher;
use matcher::{of, Field, Filter, Ranking};
fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}
fn main() {
    let mut singles = 0;
    let mut listings = 0;
    for row in std::io::stdin().lines() {
        let row = row.expect("oracle row");
        let mut pieces = row.split('\t');
        let id = pieces.next().unwrap();
        let query = hex(pieces.next().unwrap());
        let expected = pieces.next().unwrap();
        let bytes: Vec<Vec<_>> = pieces
            .map(|s| s.split(',').map(|x| (&x[..1], hex(&x[1..]))).collect())
            .collect();
        let matches = |i: usize| {
            let fs: Vec<_> = bytes[i]
                .iter()
                .map(|(k, b)| {
                    if *k == "n" {
                        Field::name(b)
                    } else {
                        Field::text(b)
                    }
                })
                .collect();
            of(&query, &fs)
        };
        let actual = if id == "ranked" || id == "filtered" {
            listings += 1;
            let rows: Vec<_> = if id == "ranked" {
                let r = Ranking::new(matches, bytes.len());
                let shown: Vec<_> = r.iter().collect();
                assert_eq!(r.count(), shown.len());
                for (index, p) in shown.iter().enumerate() {
                    assert_eq!(r.at(index), Some(*p));
                    assert_eq!(r.rank_of(*p), Some(index));
                }
                shown
            } else {
                let f = Filter::new(matches, bytes.len());
                (0..f.count()).map(|i| f.at(i).unwrap()).collect()
            };
            rows.iter()
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join(",")
        } else {
            singles += 1;
            matches(0).map_or("none.-1".into(), |m| {
                format!("{:?}.{}", m.tier, m.field).to_lowercase()
            })
        };
        assert_eq!(actual, expected, "{} {:?}", id, query)
    }
    assert_eq!(
        (singles, listings),
        (41_733, 1_182),
        "truncated or unexpected corpus"
    );
    println!("singles={singles}, listings={listings}");
}
