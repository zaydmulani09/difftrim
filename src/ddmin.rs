use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Outcome {
    Fail,
    Pass,
    Unresolved,
}

pub trait Oracle {
    fn jobs(&self) -> usize;
    fn cached(&self, atoms: &[usize]) -> Option<Outcome>;
    fn run_batch(&mut self, sets: Vec<Vec<usize>>) -> Vec<Outcome>;
    fn closure(&self, atoms: &[usize], universe: &HashSet<usize>) -> Option<Vec<usize>>;
    fn repair(&self, _atoms: &[usize], _universe: &HashSet<usize>) -> Option<Vec<usize>> {
        None
    }
    fn progress(&mut self, _units: usize, _granularity: usize) {}
    fn closure_tried(&mut self) {}
    fn note_cache_hit(&mut self) {}
}

pub type Unit = Vec<usize>;

fn atoms_of(units: &[Unit], pick: &[usize]) -> Vec<usize> {
    let mut v: Vec<usize> = pick.iter().flat_map(|&i| units[i].iter().copied()).collect();
    v.sort_unstable();
    v.dedup();
    v
}

fn split(len: usize, n: usize) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    for i in 0..n {
        let end = start + (len - start) / (n - i);
        out.push((start..end).collect());
        start = end;
    }
    out
}

fn first_fail<O: Oracle>(o: &mut O, sets: &[Vec<usize>]) -> (Option<usize>, Vec<Option<Outcome>>) {
    let mut res: Vec<Option<Outcome>> = vec![None; sets.len()];
    let jobs = o.jobs().max(1);
    let mut i = 0;
    while i < sets.len() {
        let mut wave: Vec<usize> = Vec::new();
        let mut j = i;
        while j < sets.len() && wave.len() < jobs {
            if sets[j].is_empty() {
                res[j] = Some(Outcome::Pass);
                j += 1;
                continue;
            }
            match o.cached(&sets[j]) {
                Some(r) => {
                    res[j] = Some(r);
                    if r == Outcome::Fail && !wave.is_empty() {
                        break;
                    }
                    o.note_cache_hit();
                    if r == Outcome::Fail {
                        return (Some(j), res);
                    }
                }
                None => {
                    if !wave.iter().any(|&w| sets[w] == sets[j]) {
                        wave.push(j);
                    }
                }
            }
            j += 1;
        }
        if !wave.is_empty() {
            let outs = o.run_batch(wave.iter().map(|&w| sets[w].clone()).collect());
            for (k, &w) in wave.iter().enumerate() {
                res[w] = Some(outs[k]);
            }
        }
        for k in i..j.min(sets.len()) {
            if res[k].is_none() && !sets[k].is_empty() {
                res[k] = o.cached(&sets[k]);
            }
            if res[k] == Some(Outcome::Fail) {
                return (Some(k), res);
            }
        }
        i = j;
    }
    (None, res)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deps {
    Off,
    OnDemand,
    Closed,
}

fn restrict(cur: &[Unit], atoms: &[usize]) -> Vec<Unit> {
    let keep: HashSet<usize> = atoms.iter().copied().collect();
    cur.iter()
        .filter_map(|u| {
            let v: Vec<usize> = u.iter().copied().filter(|a| keep.contains(a)).collect();
            if v.is_empty() { None } else { Some(v) }
        })
        .collect()
}

fn minus(universe: &[usize], remove: &[usize]) -> Vec<usize> {
    let r: HashSet<usize> = remove.iter().copied().collect();
    universe.iter().copied().filter(|a| !r.contains(a)).collect()
}

pub fn ddmin<O: Oracle>(o: &mut O, units: Vec<Unit>, deps: Deps) -> Vec<Unit> {
    let mut cur = units;
    let start_n = o.jobs().max(2);
    let mut n = start_n.min(cur.len()).max(2);
    while cur.len() >= 2 {
        n = n.min(cur.len());
        o.progress(cur.len(), n);
        let mut all_atoms: Vec<usize> = cur.iter().flatten().copied().collect();
        all_atoms.sort_unstable();
        let universe: HashSet<usize> = all_atoms.iter().copied().collect();
        let chunks = split(cur.len(), n);
        let subsets: Vec<Vec<usize>> = chunks.iter().map(|c| atoms_of(&cur, c)).collect();
        let closed: Vec<Option<Vec<usize>>> = if deps == Deps::Off {
            vec![None; subsets.len()]
        } else {
            subsets.iter().map(|s| o.closure(s, &universe)).collect()
        };
        let mut sets: Vec<Vec<usize>> = Vec::new();
        for (k, s) in subsets.iter().enumerate() {
            match (&closed[k], deps) {
                (Some(c), Deps::Closed) => {
                    if c.len() >= universe.len() {
                        sets.push(Vec::new());
                    } else {
                        if c.len() > s.len() {
                            o.closure_tried();
                        }
                        sets.push(c.clone());
                    }
                }
                _ => sets.push(s.clone()),
            }
        }
        if n > 2 || deps == Deps::Closed {
            for (k, s) in subsets.iter().enumerate() {
                match (&closed[k], deps) {
                    (Some(c), Deps::Closed) => sets.push(minus(&all_atoms, c)),
                    _ if n > 2 => sets.push(minus(&all_atoms, s)),
                    _ => sets.push(Vec::new()),
                }
            }
        }
        let (hit, res) = first_fail(o, &sets);
        if let Some(i) = hit {
            cur = restrict(&cur, &sets[i]);
            n = if i < chunks.len() { start_n } else { (n - 1).max(2) };
            continue;
        }
        if deps != Deps::Off {
            let mut extra: Vec<Vec<usize>> = Vec::new();
            let mut seen: HashSet<Vec<usize>> = sets.iter().cloned().collect();
            for (k, r) in res.iter().enumerate() {
                if *r != Some(Outcome::Unresolved) {
                    continue;
                }
                let mut cands: Vec<Vec<usize>> = Vec::new();
                if let Some(rp) = o.repair(&sets[k], &universe) {
                    cands.push(rp);
                }
                if deps == Deps::OnDemand {
                    if k < chunks.len() {
                        if let Some(c) = o.closure(&sets[k], &universe) {
                            cands.push(c);
                        }
                    } else if let Some(c) = &closed[k - chunks.len()] {
                        cands.push(minus(&all_atoms, c));
                    }
                }
                for c in cands {
                    if !c.is_empty() && c.len() < universe.len() && seen.insert(c.clone()) {
                        extra.push(c);
                    }
                }
            }
            let mut found = None;
            for _round in 0..3 {
                if extra.is_empty() {
                    break;
                }
                extra.sort_by_key(|c| c.len());
                extra.truncate(o.jobs().max(2) * 2);
                for _ in 0..extra.len() {
                    o.closure_tried();
                }
                let (hit, eres) = first_fail(o, &extra);
                if let Some(i) = hit {
                    found = Some(extra[i].clone());
                    break;
                }
                let mut next = Vec::new();
                for (k, r) in eres.iter().enumerate() {
                    if *r != Some(Outcome::Unresolved) {
                        continue;
                    }
                    if let Some(rp) = o.repair(&extra[k], &universe) {
                        if !rp.is_empty() && rp.len() < universe.len() && seen.insert(rp.clone()) {
                            next.push(rp);
                        }
                    }
                }
                extra = next;
            }
            if let Some(f) = found {
                cur = restrict(&cur, &f);
                n = start_n;
                continue;
            }
        }
        if n >= cur.len() {
            break;
        }
        n = (n * 2).min(cur.len());
    }
    cur
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Fake<F: Fn(&[usize]) -> Outcome> {
        f: F,
        jobs: usize,
        cache: HashMap<Vec<usize>, Outcome>,
        runs: usize,
        deps: Vec<Vec<usize>>,
    }

    impl<F: Fn(&[usize]) -> Outcome> Oracle for Fake<F> {
        fn jobs(&self) -> usize {
            self.jobs
        }
        fn cached(&self, a: &[usize]) -> Option<Outcome> {
            self.cache.get(a).copied()
        }
        fn run_batch(&mut self, sets: Vec<Vec<usize>>) -> Vec<Outcome> {
            sets.into_iter()
                .map(|s| {
                    self.runs += 1;
                    let r = (self.f)(&s);
                    self.cache.insert(s, r);
                    r
                })
                .collect()
        }
        fn closure(&self, a: &[usize], uni: &HashSet<usize>) -> Option<Vec<usize>> {
            let mut s: HashSet<usize> = a.iter().copied().collect();
            loop {
                let before = s.len();
                for g in &self.deps {
                    if g.iter().any(|x| s.contains(x)) {
                        for x in g {
                            if uni.contains(x) {
                                s.insert(*x);
                            }
                        }
                    }
                }
                if s.len() == before {
                    break;
                }
            }
            let mut v: Vec<usize> = s.into_iter().collect();
            v.sort();
            Some(v)
        }
    }

    fn units(n: usize) -> Vec<Unit> {
        (0..n).map(|i| vec![i]).collect()
    }

    fn flat(u: Vec<Unit>) -> Vec<usize> {
        let mut v: Vec<usize> = u.into_iter().flatten().collect();
        v.sort();
        v
    }

    #[test]
    fn single_culprit() {
        for jobs in [1, 2, 4, 8] {
            let mut o = Fake {
                f: |s: &[usize]| if s.contains(&37) { Outcome::Fail } else { Outcome::Pass },
                jobs,
                cache: HashMap::new(),
                runs: 0,
                deps: vec![],
            };
            let r = ddmin(&mut o, units(100), Deps::OnDemand);
            assert_eq!(flat(r), vec![37]);
            assert!(o.runs < 40, "jobs {jobs} runs {}", o.runs);
        }
    }

    #[test]
    fn interaction_pair() {
        for jobs in [1, 4] {
            let mut o = Fake {
                f: |s: &[usize]| if s.contains(&3) && s.contains(&61) { Outcome::Fail } else { Outcome::Pass },
                jobs,
                cache: HashMap::new(),
                runs: 0,
                deps: vec![],
            };
            assert_eq!(flat(ddmin(&mut o, units(80), Deps::OnDemand)), vec![3, 61]);
        }
    }

    #[test]
    fn unresolved_groups_use_closure() {
        let group = vec![10usize, 20, 30];
        let g2 = group.clone();
        let check = move |s: &[usize]| {
            let has = g2.iter().filter(|x| s.contains(x)).count();
            if has != 0 && has != g2.len() {
                return Outcome::Unresolved;
            }
            if s.contains(&20) && s.contains(&45) {
                Outcome::Fail
            } else {
                Outcome::Pass
            }
        };
        let check2 = check.clone();
        let mut with = Fake { f: check.clone(), jobs: 1, cache: HashMap::new(), runs: 0, deps: vec![group.clone()] };
        let r1 = flat(ddmin(&mut with, units(60), Deps::OnDemand));
        let mut without = Fake { f: check, jobs: 1, cache: HashMap::new(), runs: 0, deps: vec![group] };
        let r2 = flat(ddmin(&mut without, units(60), Deps::Off));
        let mut closed = Fake { f: check2, jobs: 1, cache: HashMap::new(), runs: 0, deps: vec![vec![10, 20, 30]] };
        let r3 = flat(ddmin(&mut closed, units(60), Deps::Closed));
        assert_eq!(r3, vec![10, 20, 30, 45]);
        assert!(closed.runs <= with.runs, "{} vs {}", closed.runs, with.runs);
        assert_eq!(r1, vec![10, 20, 30, 45]);
        assert_eq!(r2, vec![10, 20, 30, 45]);
        assert!(with.runs <= without.runs, "{} vs {}", with.runs, without.runs);
    }
}
