//! A layer's rows as marks' records: each channel's value read as its type
//! says (numbers, times cut to their unit, bins), aggregated when a
//! channel aggregates, plus what its tooltip shows.

use std::collections::{BTreeMap, btree_map::Entry};

use super::data::{self, Datum, Op, Row};
use super::format;
use super::spec::{Ch, Def, Layer, MarkKind, Ty};

const _: () = assert!(Ch::ALL.len() <= u32::BITS as usize);

/// One mark's values, by channel (`Ch::ix`), Null where a channel isn't
/// encoded or its value is missing.
#[derive(Clone, Debug)]
pub struct Rec {
    pub v: Vec<Datum>,
    /// The tooltip's values, one per [`Encoded::tips`].
    pub tips: Vec<Datum>,
    /// Bitmask of channels whose `condition` predicate holds on this row.
    pub cond_mask: u32,
}

impl Rec {
    pub fn get(&self, ch: Ch) -> &Datum {
        &self.v[ch.ix()]
    }

    pub fn num(&self, ch: Ch) -> Option<f64> {
        self.v[ch.ix()].num()
    }

    pub fn cond(&self, ch: Ch) -> bool {
        (self.cond_mask & (1u32 << ch.ix())) != 0
    }
}

/// What a tooltip line shows.
#[derive(Clone, Debug)]
pub struct Tip {
    pub title: String,
    pub def: Def,
    /// The end of a bin or time span, shown as `start – end`.
    pub end: Option<Ch>,
}

#[derive(Debug)]
pub struct Encoded {
    pub recs: Vec<Rec>,
    pub tips: Vec<Tip>,
}

/// A value read as `def`'s type says: numbers, times (cut to its unit),
/// or as it is.
pub fn convert(def: &Def, raw: &Datum) -> Datum {
    if let Some(unit) = def.unit {
        return raw.time().map_or(Datum::Null, |t| Datum::Num(unit.apply(t)));
    }
    match def.ty {
        Ty::Temporal => raw.time().map_or(Datum::Null, Datum::Num),
        Ty::Quantitative => raw.num().map_or(Datum::Null, Datum::Num),
        Ty::Nominal | Ty::Ordinal => raw.clone(),
    }
}

/// The value a def reads from a row (before aggregating).
fn read(def: &Def, row: &Row, bins: Option<(f64, f64)>) -> Datum {
    if let Some(d) = &def.datum {
        return if def.ty == Ty::Temporal {
            d.time().map_or(Datum::Null, Datum::Num)
        } else {
            d.clone()
        };
    }
    let Some(field) = &def.field else { return Datum::Null };
    let v = convert(def, data::get(row, field));
    match (bins, v.num()) {
        (Some((start, step)), Some(n)) if def.bin.is_some() => {
            Datum::Num(start + ((n - start) / step).floor() * step)
        }
        _ => v,
    }
}

fn bins_of(def: &Def, rows: &[Row]) -> Option<(f64, f64)> {
    let bin = def.bin.as_ref()?;
    let field = def.field.as_ref()?;
    bin.layout(rows.iter().filter_map(|r| data::get(r, field).num()))
}

pub fn encode(layer: &Layer) -> Encoded {
    let enc = &layer.enc;
    let rows = &layer.rows;
    let defs: Vec<Option<&Def>> = Ch::ALL.iter().map(|ch| enc.get(*ch)).collect();
    let bins: Vec<Option<(f64, f64)>> =
        defs.iter().map(|d| d.and_then(|d| bins_of(d, rows))).collect();
    let tips = tips_of(layer);
    let tip_bins: Vec<Option<(f64, f64)>> = tips.iter().map(|t| bins_of(&t.def, rows)).collect();

    let read_row = |row: &Row| -> Rec {
        let mut v: Vec<Datum> = defs
            .iter()
            .zip(&bins)
            .map(|(d, b)| d.map_or(Datum::Null, |d| read(d, row, *b)))
            .collect();
        if !enc.more_detail.is_empty() {
            let mut key = v[Ch::Detail.ix()].text();
            for d in &enc.more_detail {
                key.push('\u{1f}');
                key.push_str(&read(d, row, None).text());
            }
            v[Ch::Detail.ix()] = Datum::Str(key);
        }
        let tips = tips.iter().zip(&tip_bins).map(|(t, b)| read(&t.def, row, *b)).collect();
        let mut cond_mask = 0u32;
        for (i, d) in defs.iter().enumerate() {
            if d.and_then(|d| d.condition.as_ref()).is_some_and(|(pred, _)| pred.test(row)) {
                cond_mask |= 1u32 << i;
            }
        }
        Rec { v, tips, cond_mask }
    };

    let aggregates = defs.iter().any(|d| d.is_some_and(|d| d.aggregate.is_some()))
        || tips.iter().any(|t| t.def.aggregate.is_some());
    let reads_data = defs.iter().flatten().any(|d| d.is_data())
        || !enc.more_detail.is_empty()
        || tips.iter().any(|t| t.def.is_data());
    let mut recs: Vec<Rec> = if !reads_data {
        // Constants only (a rule at `datum: 50`): one mark, whatever the data.
        vec![read_row(&Row::new())]
    } else if aggregates {
        aggregate(rows.iter().map(read_row), &defs, &tips)
    } else {
        rows.iter().map(read_row).collect()
    };

    // Bins and time units on bars span to their end.
    for (ch, end) in [(Ch::X, Ch::X2), (Ch::Y, Ch::Y2)] {
        let Some(def) = defs[ch.ix()] else { continue };
        if defs[end.ix()].is_some() {
            continue;
        }
        if let Some((_, step)) = bins[ch.ix()] {
            for r in &mut recs {
                if let Some(n) = r.num(ch) {
                    r.v[end.ix()] = Datum::Num(n + step);
                }
            }
        } else if let (Some(unit), Ty::Temporal, MarkKind::Bar | MarkKind::Rect) =
            (def.unit, def.ty, layer.mark.kind)
        {
            for r in &mut recs {
                if let Some(n) = r.num(ch) {
                    r.v[end.ix()] = Datum::Num(unit.next(n));
                }
            }
        }
    }
    Encoded { recs, tips }
}

/// Rows grouped by every value that isn't aggregated, in the order the
/// groups first appear; aggregated channels computed per group.
fn aggregate(recs: impl Iterator<Item = Rec>, defs: &[Option<&Def>], tips: &[Tip]) -> Vec<Rec> {
    let agg: Vec<Option<Op>> = defs.iter().map(|d| d.and_then(|d| d.aggregate)).collect();
    let tip_agg: Vec<Option<Op>> = tips.iter().map(|t| t.def.aggregate).collect();
    let mut index: BTreeMap<Vec<Datum>, usize> = BTreeMap::new();
    let mut groups: Vec<Vec<Rec>> = Vec::new();
    for rec in recs {
        let key: Vec<Datum> = rec
            .v
            .iter()
            .zip(&agg)
            .filter(|(_, a)| a.is_none())
            .map(|(v, _)| v.clone())
            .chain(
                rec.tips.iter().zip(&tip_agg).filter(|(_, a)| a.is_none()).map(|(v, _)| v.clone()),
            )
            .collect();
        match index.entry(key) {
            Entry::Occupied(ix) => groups[*ix.get()].push(rec),
            Entry::Vacant(slot) => {
                slot.insert(groups.len());
                groups.push(vec![rec]);
            }
        }
    }
    groups
        .into_iter()
        .filter_map(|members| {
            let first = members.first()?.clone();
            let mut out = first;
            for (i, op) in agg.iter().enumerate() {
                if let Some(op) = op {
                    let values: Vec<Datum> = members.iter().map(|r| r.v[i].clone()).collect();
                    out.v[i] = data::num_or_null(op.apply(&values));
                }
            }
            for (i, op) in tip_agg.iter().enumerate() {
                if let Some(op) = op {
                    let values: Vec<Datum> = members.iter().map(|r| r.tips[i].clone()).collect();
                    out.tips[i] = data::num_or_null(op.apply(&values));
                }
            }
            Some(out)
        })
        .collect()
}

/// What the layer's tooltips show: the `tooltip` channel's fields, or
/// (when it has none) every encoded field. None when they're off.
fn tips_of(layer: &Layer) -> Vec<Tip> {
    use super::spec::Tooltip;
    if layer.mark.tooltip == Some(false) {
        return Vec::new();
    }
    match &layer.enc.tooltip {
        Tooltip::Off => Vec::new(),
        Tooltip::Defs(defs) => defs
            .iter()
            .map(|d| Tip {
                title: d.title().unwrap_or_else(|| d.default_title()),
                def: d.clone(),
                end: None,
            })
            .collect(),
        Tooltip::Default => {
            let mut tips: Vec<Tip> = Vec::new();
            for ch in [
                Ch::X,
                Ch::Y,
                Ch::Theta,
                Ch::Color,
                Ch::StrokeDash,
                Ch::Shape,
                Ch::Size,
                Ch::XOffset,
                Ch::YOffset,
                Ch::Detail,
                Ch::Text,
            ] {
                let Some(def) = layer.enc.data(ch) else { continue };
                let same = |t: &Tip| {
                    t.def.field == def.field
                        && t.def.aggregate == def.aggregate
                        && t.def.unit == def.unit
                };
                if tips.iter().any(same) {
                    continue;
                }
                let end = match ch {
                    Ch::X if def.bin.is_some() => Some(Ch::X2),
                    Ch::Y if def.bin.is_some() => Some(Ch::Y2),
                    _ => None,
                };
                let title = def.title().unwrap_or_else(|| def.default_title());
                tips.push(Tip { title, def: def.clone(), end });
            }
            tips
        }
    }
}

/// A value as text, as its def says: its `format`, its time unit's, or the
/// plain way for its type.
pub fn text_of(def: &Def, d: &Datum) -> String {
    if d.is_null() {
        return "—".into();
    }
    let format = def.format.as_deref().or(def.axis.format.as_deref());
    let timeish = def.unit.is_some() || def.ty == Ty::Temporal;
    if timeish && let Some(t) = d.num() {
        return match (format, def.unit) {
            (Some(f), _) => format::time(f, t),
            (None, Some(unit)) => format::time(&unit.format(), t),
            (None, None) => format::plain_time(t),
        };
    }
    if let (Datum::Num(n), true) = (d, def.ty == Ty::Quantitative || def.aggregate.is_some()) {
        return format
            .and_then(|f| format::number(f, *n))
            .unwrap_or_else(|| format::plain_number(*n));
    }
    if let (Datum::Num(n), Some(f)) = (d, format) {
        return format::number(f, *n).unwrap_or_else(|| d.text());
    }
    d.text()
}

/// The tooltip of a record: one `title: value` line per tip.
pub fn tooltip(enc: &Encoded, rec: &Rec) -> String {
    let mut lines = Vec::with_capacity(enc.tips.len());
    for (tip, value) in enc.tips.iter().zip(&rec.tips) {
        let mut text = text_of(&tip.def, value);
        if let Some(end) = tip.end
            && !rec.get(end).is_null()
        {
            text = format!("{text} – {}", text_of(&tip.def, rec.get(end)));
        }
        if tip.title.is_empty() {
            lines.push(text);
        } else {
            lines.push(format!("{}: {text}", tip.title));
        }
    }
    let mut out = lines.join("\n");
    if out.chars().count() > 600 {
        out = out.chars().take(600).collect::<String>() + "…";
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vegalite::spec;

    fn encoded(src: &str) -> Vec<Encoded> {
        spec::parse(src).unwrap().layers.iter().map(encode).collect()
    }

    #[test]
    fn aggregates_group_by_the_other_channels() {
        let e = &encoded(
            r#"{"data":{"values":[{"a":"x","c":"p","b":1},{"a":"x","c":"p","b":2},{"a":"x","c":"q","b":5},{"a":"y","c":"p","b":4}]},
               "mark":"bar","encoding":{"x":{"field":"a","type":"nominal"},"y":{"field":"b","aggregate":"sum","type":"quantitative"},
               "color":{"field":"c","type":"nominal"}}}"#,
        )[0];
        let sums: Vec<(String, String, f64)> = e
            .recs
            .iter()
            .map(|r| (r.get(Ch::X).text(), r.get(Ch::Color).text(), r.num(Ch::Y).unwrap()))
            .collect();
        assert_eq!(
            sums,
            [
                ("x".into(), "p".into(), 3.),
                ("x".into(), "q".into(), 5.),
                ("y".into(), "p".into(), 4.)
            ]
        );
        assert_eq!(tooltip(e, &e.recs[0]), "a: x\nSum of b: 3\nc: p");
    }

    #[test]
    fn counts_bins_and_time_units() {
        let e = &encoded(
            r#"{"data":{"values":[{"v":1.5},{"v":2.5},{"v":2.7},{"v":9.1}]},"mark":"bar",
               "encoding":{"x":{"field":"v","bin":true},"y":{"aggregate":"count"}}}"#,
        )[0];
        let bins: Vec<(f64, f64, f64)> = e
            .recs
            .iter()
            .map(|r| (r.num(Ch::X).unwrap(), r.num(Ch::X2).unwrap(), r.num(Ch::Y).unwrap()))
            .collect();
        assert_eq!(bins, [(1., 2., 1.), (2., 3., 2.), (9., 10., 1.)]);
        assert_eq!(tooltip(e, &e.recs[1]), "v (binned): 2 – 3\nCount of Records: 2");

        let e = &encoded(
            r#"{"data":{"values":[{"d":"2024-01-03","v":1},{"d":"2024-01-20","v":2},{"d":"2024-02-02","v":4}]},"mark":"bar",
               "encoding":{"x":{"field":"d","timeUnit":"yearmonth","type":"temporal"},"y":{"field":"v","aggregate":"mean"}}}"#,
        )[0];
        assert_eq!(e.recs.len(), 2);
        assert_eq!(e.recs[0].num(Ch::Y), Some(1.5));
        assert_eq!(text_of(&e.tips[0].def, e.recs[1].get(Ch::X)), "Feb 2024");
        assert!(e.recs[0].num(Ch::X2).unwrap() > e.recs[0].num(Ch::X).unwrap());
    }

    #[test]
    fn explicit_tooltips_and_formats() {
        let e = &encoded(
            r#"{"data":{"values":[{"a":"x","b":0.256,"n":"note"}]},"mark":"point",
               "encoding":{"x":{"field":"a"},"y":{"field":"b","type":"quantitative","format":".0%"},
               "tooltip":[{"field":"n","title":"Note"},{"field":"b","format":".1%","type":"quantitative"}]}}"#,
        )[0];
        assert_eq!(tooltip(e, &e.recs[0]), "Note: note\nb: 25.6%");
        let off = &encoded(
            r#"{"data":{"values":[{"a":1}]},"mark":{"type":"point","tooltip":false},"encoding":{"x":{"field":"a"}}}"#,
        )[0];
        assert!(off.tips.is_empty());
    }
}
