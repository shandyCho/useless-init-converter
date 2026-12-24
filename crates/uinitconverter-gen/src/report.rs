//! The translation report (`initconvert-gen plan`).

use super::*;

pub fn report(plan: &Plan) -> String {
    let mut s = String::new();
    let count = |k: Kind| plan.units.values().filter(|p| p.kind == k).count();
    let clean = plan
        .units
        .values()
        .filter(|p| p.kind != Kind::Bundle && p.warnings.is_empty())
        .count();
    let _ = writeln!(
        s,
        "{}",
        genout::translated_line(
            count(Kind::Longrun),
            count(Kind::Oneshot),
            count(Kind::Bundle),
            clean
        )
    );
    let _ = writeln!(s, "skipped: {}", plan.skipped.len());
    if !plan.broken_cycles.is_empty() {
        let _ = writeln!(s, "cycles broken: {}", plan.broken_cycles.join(", "));
    }
    let _ = writeln!(s);
    for p in plan.units.values() {
        let _ = writeln!(s, "{}", genout::unit_line(&p.id, p.kind.as_str()));
        if p.on_demand {
            let _ = writeln!(
                s,
                "    on demand: started on the first activity on its sockets"
            );
        }
        if !p.deps.is_empty() {
            let label = if p.kind == Kind::Bundle {
                "contents"
            } else {
                "depends"
            };
            let deps: Vec<&str> = p.deps.iter().map(String::as_str).collect();
            let _ = writeln!(s, "    {label}: {}", deps.join(" "));
        }
        for w in &p.warnings {
            let _ = writeln!(s, "    warning: {w}");
        }
    }
    let _ = writeln!(s, "\n{}", genout::skipped_heading());
    for (n, why) in &plan.skipped {
        let _ = writeln!(s, "{}", genout::skipped_line(n, why));
    }
    s
}
