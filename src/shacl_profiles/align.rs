//! Term alignment: a profile written in other terms than the data.
//!
//! A profile on a reference model asks for `ref:name`; the data, in a local
//! model, says `local:naam`. When a model graph in scope links the two, the
//! local property stands in for the profile's path, and the same goes for a
//! class. Only links that say the two terms mean the same are followed, one
//! step, in either direction:
//!
//! * `skos:exactMatch`, `skos:closeMatch`, `owl:sameAs`;
//! * `owl:equivalentProperty` between properties, `owl:equivalentClass`
//!   between classes.
//!
//! `skos:relatedMatch`, `skos:broadMatch` and `skos:narrowMatch` are never
//! followed: a related, broader or narrower term is another term. Alignment
//! is for counting and display. Validation does not use it.

use oxigraph::model::{GraphNameRef, NamedNodeRef, NamedOrBlankNode, Term};

use super::content::AlignedTerm;
use crate::store::TripleStore;

const SKOS_EXACT_MATCH: &str = "http://www.w3.org/2004/02/skos/core#exactMatch";
const SKOS_CLOSE_MATCH: &str = "http://www.w3.org/2004/02/skos/core#closeMatch";
const OWL_SAME_AS: &str = "http://www.w3.org/2002/07/owl#sameAs";
const OWL_EQUIVALENT_PROPERTY: &str = "http://www.w3.org/2002/07/owl#equivalentProperty";
const OWL_EQUIVALENT_CLASS: &str = "http://www.w3.org/2002/07/owl#equivalentClass";

/// The links that align two properties, with the name each is reported by.
pub(crate) const PROPERTY_LINKS: [(&str, &str); 4] = [
    (SKOS_EXACT_MATCH, "skos:exactMatch"),
    (SKOS_CLOSE_MATCH, "skos:closeMatch"),
    (OWL_EQUIVALENT_PROPERTY, "owl:equivalentProperty"),
    (OWL_SAME_AS, "owl:sameAs"),
];

/// The links that align two classes.
pub(crate) const CLASS_LINKS: [(&str, &str); 4] = [
    (SKOS_EXACT_MATCH, "skos:exactMatch"),
    (SKOS_CLOSE_MATCH, "skos:closeMatch"),
    (OWL_EQUIVALENT_CLASS, "owl:equivalentClass"),
    (OWL_SAME_AS, "owl:sameAs"),
];

/// The terms `graphs` link to `term` with one of `links`, in either
/// direction, each once under the first link found, sorted.
pub(crate) fn aligned(
    store: &TripleStore,
    term: &str,
    links: &[(&str, &'static str)],
    graphs: &[String],
) -> Vec<AlignedTerm> {
    let Ok(this) = NamedNodeRef::new(term) else {
        return Vec::new();
    };
    let mut out: Vec<AlignedTerm> = Vec::new();
    let mut note = |other: String, via: &'static str| {
        if other != term && !out.iter().any(|a| a.term == other) {
            out.push(AlignedTerm { term: other, via });
        }
    };
    for (link, via) in links {
        let link = NamedNodeRef::new_unchecked(link);
        for g in graphs {
            let Ok(g) = NamedNodeRef::new(g) else {
                continue;
            };
            let g = GraphNameRef::NamedNode(g);
            for q in store
                .store()
                .quads_for_pattern(Some(this.into()), Some(link), None, Some(g))
                .flatten()
            {
                if let Term::NamedNode(o) = q.object {
                    note(o.into_string(), via);
                }
            }
            for q in store
                .store()
                .quads_for_pattern(None, Some(link), Some(this.into()), Some(g))
                .flatten()
            {
                if let NamedOrBlankNode::NamedNode(s) = q.subject {
                    note(s.into_string(), via);
                }
            }
        }
    }
    out.sort_by(|a, b| a.term.cmp(&b.term));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODEL: &str = "http://example.org/model";
    const NAME: &str = "http://example.org/ref/name";

    fn store(ttl: &str) -> TripleStore {
        let s = TripleStore::in_memory().unwrap();
        s.load_str(
            &format!(
                "@prefix skos: <http://www.w3.org/2004/02/skos/core#> .\n\
                 @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
                 @prefix ref: <http://example.org/ref/> .\n\
                 @prefix local: <http://example.org/local/> .\n{ttl}"
            ),
            oxigraph::io::RdfFormat::Turtle,
            Some(MODEL),
        )
        .unwrap();
        s
    }

    fn found(s: &TripleStore) -> Vec<(String, &'static str)> {
        aligned(s, NAME, &PROPERTY_LINKS, &[MODEL.to_string()])
            .into_iter()
            .map(|a| (a.term, a.via))
            .collect()
    }

    #[test]
    fn a_link_is_followed_in_either_direction_and_named() {
        let s = store(
            "local:naam skos:closeMatch ref:name .\n\
             ref:name owl:equivalentProperty local:label .\n",
        );
        assert_eq!(
            found(&s),
            vec![
                (
                    "http://example.org/local/label".to_string(),
                    "owl:equivalentProperty"
                ),
                (
                    "http://example.org/local/naam".to_string(),
                    "skos:closeMatch"
                ),
            ]
        );
    }

    #[test]
    fn related_broader_and_narrower_terms_are_not_aligned() {
        let s = store(
            "local:a skos:relatedMatch ref:name .\n\
             local:b skos:broadMatch ref:name .\n\
             ref:name skos:narrowMatch local:c .\n\
             local:d owl:equivalentClass ref:name .\n",
        );
        // `owl:equivalentClass` links classes, not properties.
        assert!(found(&s).is_empty());
    }

    #[test]
    fn a_link_is_followed_one_step_only() {
        let s = store(
            "local:naam skos:exactMatch ref:name .\n\
             local:titel skos:exactMatch local:naam .\n",
        );
        assert_eq!(
            found(&s),
            vec![(
                "http://example.org/local/naam".to_string(),
                "skos:exactMatch"
            )]
        );
    }
}
