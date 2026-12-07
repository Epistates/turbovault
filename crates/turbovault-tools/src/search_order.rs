//! Ordering search hits by path without reading every path.
//!
//! Hits with equal scores, and listings with no words to rank by, are ordered
//! by path, a fast field. tantivy's `SortByString` turns each segment's best
//! hits into strings before merging the segments, and each of those lookups
//! decompresses a block of the term dictionary on its own
//! (quickwit-oss/tantivy#2776). That cost grows with the number of segments,
//! and ranking by score almost never needs it: a path only breaks a tie.
//!
//! [`SortByPath`] orders the same way, but its key holds the path's ordinal in
//! its segment's dictionary and reads the path only when it has to: two hits
//! in one segment compare by ordinal, which follows the path's order, and a
//! path is read at most once, the first time a hit is compared with one from
//! another segment.

use std::cmp::Ordering;
use std::fmt;
use std::sync::{Arc, OnceLock};

use tantivy::collector::sort_key::{NaturalComparator, SegmentSortKeyComputer, SortKeyComputer};
use tantivy::columnar::StrColumn;
use tantivy::index::SegmentId;
use tantivy::termdict::TermOrdinal;
use tantivy::{DocId, Score, SegmentReader};

/// Sorts by the first value of a string fast field, as `SortByString` does,
/// reading values only to compare hits from different segments.
#[derive(Debug, Clone)]
pub(crate) struct SortByPath {
    field: &'static str,
}

impl SortByPath {
    pub(crate) fn for_field(field: &'static str) -> Self {
        Self { field }
    }
}

impl SortKeyComputer for SortByPath {
    type SortKey = Option<PathKey>;
    type Child = SegmentPaths;
    type Comparator = NaturalComparator;

    fn segment_sort_key_computer(&self, reader: &SegmentReader) -> tantivy::Result<SegmentPaths> {
        Ok(SegmentPaths {
            segment: reader.segment_id(),
            column: reader.fast_fields().str(self.field)?.map(Arc::new),
        })
    }
}

/// [`SortByPath`] for one segment.
pub(crate) struct SegmentPaths {
    segment: SegmentId,
    column: Option<Arc<StrColumn>>,
}

impl SegmentSortKeyComputer for SegmentPaths {
    type SortKey = Option<PathKey>;
    type SegmentSortKey = Option<TermOrdinal>;
    type SegmentComparator = NaturalComparator;

    fn segment_sort_key(&mut self, doc: DocId, _score: Score) -> Option<TermOrdinal> {
        self.column.as_ref()?.ords().first(doc)
    }

    fn convert_segment_sort_key(&self, ord: Option<TermOrdinal>) -> Option<PathKey> {
        Some(PathKey {
            segment: self.segment,
            ord: ord?,
            column: self.column.clone()?,
            path: Arc::new(OnceLock::new()),
        })
    }
}

/// A hit's path, as its segment's ordinal, read the first time it's needed.
#[derive(Clone)]
pub(crate) struct PathKey {
    segment: SegmentId,
    ord: TermOrdinal,
    column: Arc<StrColumn>,
    path: Arc<OnceLock<Vec<u8>>>,
}

impl PathKey {
    fn bytes(&self) -> &[u8] {
        self.path.get_or_init(|| {
            let mut bytes = Vec::new();
            // An ordinal from the segment's own column is always in its
            // dictionary; were it not, the path would sort first.
            let _ = self.column.dictionary().ord_to_term(self.ord, &mut bytes);
            bytes
        })
    }
}

impl Ord for PathKey {
    fn cmp(&self, other: &Self) -> Ordering {
        if self.segment == other.segment {
            // A dictionary's ordinals follow its terms' byte order.
            self.ord.cmp(&other.ord)
        } else {
            self.bytes().cmp(other.bytes())
        }
    }
}

impl PartialOrd for PathKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for PathKey {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for PathKey {}

impl fmt::Debug for PathKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PathKey")
            .field(&String::from_utf8_lossy(self.bytes()))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tantivy::collector::TopDocs;
    use tantivy::collector::sort_key::{SortBySimilarityScore, SortByString};
    use tantivy::indexer::NoMergePolicy;
    use tantivy::query::{AllQuery, Query, QueryParser};
    use tantivy::schema::{FAST, STORED, STRING, Schema, TEXT, Value};
    use tantivy::{Index, Order, Searcher, TantivyDocument, doc};

    /// Notes spread over several segments, written out of path order, with
    /// few distinct scores so most hits tie and need their paths compared.
    fn index() -> (Searcher, Box<dyn Query>) {
        let mut schema = Schema::builder();
        let path = schema.add_text_field("path", STRING | STORED | FAST);
        let body = schema.add_text_field("body", TEXT);
        let index = Index::create_in_ram(schema.build());
        let mut writer = index.writer_with_num_threads(1, 15_000_000).unwrap();
        writer.set_merge_policy(Box::new(NoMergePolicy));
        for i in 0..300u32 {
            let text = if i % 3 == 0 {
                "roadmap decision"
            } else {
                "roadmap"
            };
            let name = format!("area-{:02}/note-{:03}.md", (i * 7) % 11, (i * 37) % 300);
            writer
                .add_document(doc!(path => name, body => text))
                .unwrap();
            if i % 40 == 39 {
                writer.commit().unwrap();
            }
        }
        writer.commit().unwrap();
        let searcher = index.reader().unwrap().searcher();
        assert!(
            searcher.segment_readers().len() > 5,
            "the test needs several segments"
        );
        let query = QueryParser::for_index(&index, vec![body])
            .parse_query("roadmap decision")
            .unwrap();
        (searcher, query)
    }

    fn paths(searcher: &Searcher, hits: impl Iterator<Item = tantivy::DocAddress>) -> Vec<String> {
        hits.map(|address| {
            let document: TantivyDocument = searcher.doc(address).unwrap();
            let field = searcher.schema().get_field("path").unwrap();
            document
                .get_first(field)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect()
    }

    #[test]
    fn ranked_hits_tie_by_path_as_sort_by_string_orders_them() {
        let (searcher, query) = index();
        for (offset, limit) in [(0, 10), (0, 25), (10, 10), (95, 30)] {
            let page = || TopDocs::with_limit(limit).and_offset(offset);
            let ours = searcher
                .search(
                    &query,
                    &page().order_by((
                        (SortBySimilarityScore, Order::Desc),
                        (SortByPath::for_field("path"), Order::Asc),
                    )),
                )
                .unwrap();
            let theirs = searcher
                .search(
                    &query,
                    &page().order_by((
                        (SortBySimilarityScore, Order::Desc),
                        (SortByString::for_field("path"), Order::Asc),
                    )),
                )
                .unwrap();
            assert_eq!(
                paths(&searcher, ours.into_iter().map(|(_, address)| address)),
                paths(&searcher, theirs.into_iter().map(|(_, address)| address)),
                "offset {offset}, limit {limit}"
            );
        }
    }

    #[test]
    fn a_listing_is_in_path_order() {
        let (searcher, _) = index();
        let listed = searcher
            .search(
                &AllQuery,
                &TopDocs::with_limit(300).order_by((SortByPath::for_field("path"), Order::Asc)),
            )
            .unwrap();
        let listed = paths(&searcher, listed.into_iter().map(|(_, address)| address));
        let mut sorted = listed.clone();
        sorted.sort();
        assert_eq!(listed, sorted);
        assert_eq!(listed.len(), 300);
    }
}
