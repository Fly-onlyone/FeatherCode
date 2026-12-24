use super::*;
use ChunkKind::{Conflict, OneSide, Same};
use Side::{Left, Right};
use pretty_assertions::assert_eq;

fn merge(base: &str, left: &str, right: &str) -> ThreeWay {
    ThreeWay::new(Some(base.into()), left.into(), right.into())
}

fn kinds(three_way: &ThreeWay) -> Vec<ChunkKind> {
    three_way.chunks.iter().map(|chunk| chunk.kind).collect()
}

/// Puts the texts that `choose` returns in the place of the chunks.
fn composed(three_way: &ThreeWay, choose: impl Fn(&Chunk) -> String) -> String {
    let mut text = String::new();
    let mut line = 0;
    for chunk in &three_way.chunks {
        text.push_str(three_way.base.slice(&(line..chunk.base.start)));
        text.push_str(&choose(chunk));
        line = chunk.base.end;
    }
    text.push_str(three_way.base.slice(&(line..three_way.base.count())));
    text
}

/// The merged text, with the base in the place of a conflict.
fn merged(three_way: &ThreeWay) -> String {
    composed(three_way, |chunk| {
        match chunk.kind {
            OneSide(side) => three_way.text_of(chunk, side),
            Same => three_way.text_of(chunk, Left),
            Conflict => three_way.base_text_of(chunk),
        }
        .to_string()
    })
}

#[test]
fn changes_of_different_lines_are_both_taken() {
    let three_way = merge("a\nb\nc\nd\ne\n", "A\nb\nc\nd\ne\n", "a\nb\nc\nd\nE\n");
    assert_eq!(kinds(&three_way), [OneSide(Left), OneSide(Right)]);
    assert_eq!(merged(&three_way), "A\nb\nc\nd\nE\n");
}

#[test]
fn different_changes_of_one_line_are_a_conflict() {
    let three_way = merge("a\nb\nc\n", "a\nleft\nc\n", "a\nright\nc\n");
    assert_eq!(
        three_way.chunks,
        [Chunk {
            left: 1..2,
            base: 1..2,
            right: 1..2,
            kind: Conflict,
        }]
    );
    assert_eq!(three_way.text_of(&three_way.chunks[0], Left), "left\n");
    assert_eq!(three_way.text_of(&three_way.chunks[0], Right), "right\n");
}

#[test]
fn the_same_change_on_both_sides_is_no_conflict() {
    let three_way = merge("a\nb\nc\n", "a\nnew\nc\n", "a\nnew\nc\n");
    assert_eq!(kinds(&three_way), [Same]);
    assert_eq!(merged(&three_way), "a\nnew\nc\n");

    let inserted = merge("a\n\nb\n", "a\n\nnew\n\nb\n", "a\n\nnew\n\nb\n");
    assert_eq!(kinds(&inserted), [Same]);
    assert_eq!(merged(&inserted), "a\n\nnew\n\nb\n");

    let deleted = merge("a\nb\nc\n", "a\nc\n", "a\nc\n");
    assert_eq!(kinds(&deleted), [Same]);
    assert_eq!(merged(&deleted), "a\nc\n");
}

#[test]
fn changes_of_neighbouring_lines_are_one_conflict() {
    let three_way = merge("a\nb\nc\nd\n", "a\nB\nc\nd\n", "a\nb\nC\nd\n");
    assert_eq!(
        three_way.chunks,
        [Chunk {
            left: 1..3,
            base: 1..3,
            right: 1..3,
            kind: Conflict,
        }]
    );
    assert_eq!(three_way.text_of(&three_way.chunks[0], Left), "B\nc\n");
    assert_eq!(three_way.text_of(&three_way.chunks[0], Right), "b\nC\n");
}

#[test]
fn one_line_between_two_changes_keeps_them_apart() {
    let three_way = merge("a\nb\nc\nd\n", "A\nb\nc\nd\n", "a\nb\nC\nd\n");
    assert_eq!(kinds(&three_way), [OneSide(Left), OneSide(Right)]);
    assert_eq!(merged(&three_way), "A\nb\nC\nd\n");
}

#[test]
fn lines_added_at_the_same_place_are_a_conflict() {
    let three_way = merge("a\nb\n", "a\nleft\nb\n", "a\nright 1\nright 2\nb\n");
    assert_eq!(
        three_way.chunks,
        [Chunk {
            left: 1..2,
            base: 1..1,
            right: 1..3,
            kind: Conflict,
        }]
    );
}

#[test]
fn a_deletion_against_a_change_is_a_conflict() {
    let three_way = merge("a\nb\nc\n", "a\nc\n", "a\nB\nc\n");
    assert_eq!(kinds(&three_way), [Conflict]);
    assert_eq!(three_way.text_of(&three_way.chunks[0], Left), "");
    assert_eq!(three_way.text_of(&three_way.chunks[0], Right), "B\n");
}

#[test]
fn a_wide_change_swallows_the_small_ones_of_the_other_side() {
    let three_way = merge(
        "1\n2\n3\n4\n5\n6\n7\n8\n",
        "1\nx\ny\nz\n7\n8\n",
        "1\n2\nthree\n4\nfive\n6\n7\n8\n",
    );
    assert_eq!(
        three_way.chunks,
        [Chunk {
            left: 1..4,
            base: 1..6,
            right: 1..6,
            kind: Conflict,
        }]
    );
}

#[test]
fn changes_at_the_start_and_at_the_end_are_found() {
    let three_way = merge("b\nc\n", "a\nb\nc\n", "b\nc\nd\n");
    assert_eq!(kinds(&three_way), [OneSide(Left), OneSide(Right)]);
    assert_eq!(three_way.chunks[0].base, 0..0);
    assert_eq!(three_way.chunks[1].base, 2..2);
    assert_eq!(merged(&three_way), "a\nb\nc\nd\n");

    let three_way = merge("a\nb\nc\n", "b\nc\n", "a\nb\n");
    assert_eq!(merged(&three_way), "b\n");
}

#[test]
fn a_missing_line_break_at_the_end_is_a_change_of_the_last_line() {
    let added = merge("a\nb\nc", "a\nb\nc\n", "A\nb\nc");
    assert_eq!(kinds(&added), [OneSide(Right), OneSide(Left)]);
    assert_eq!(merged(&added), "A\nb\nc\n");

    let removed = merge("a\nb\nc\n", "a\nb\nc", "a\nb\nc\nd\n");
    assert_eq!(kinds(&removed), [Conflict]);

    let kept = merge("a\nb\nc", "a\nb\nC", "A\nb\nc");
    assert_eq!(merged(&kept), "A\nb\nC");

    let appended = merge("a\nb", "a\nb\nc", "a\nb");
    assert_eq!(merged(&appended), "a\nb\nc");
}

#[test]
fn empty_texts_have_no_lines() {
    assert!(merge("", "", "").chunks.is_empty());
    assert_eq!(merged(&merge("", "a\n", "")), "a\n");
    assert_eq!(merged(&merge("a\n", "", "a\n")), "");
    assert_eq!(kinds(&merge("a\n", "", "b\n")), [Conflict]);
    assert_eq!(kinds(&merge("", "a\n", "b\n")), [Conflict]);
}

#[test]
fn without_an_ancestor_every_difference_is_a_conflict() {
    let three_way = ThreeWay::new(
        None,
        "same\nleft\nmiddle\nend\n".into(),
        "same\nright\nmiddle\nend\nmore\n".into(),
    );
    assert_eq!(three_way.base.text(), "same\nmiddle\nend\n");
    assert_eq!(
        three_way.chunks,
        [
            Chunk {
                left: 1..2,
                base: 1..1,
                right: 1..2,
                kind: Conflict,
            },
            Chunk {
                left: 4..4,
                base: 3..3,
                right: 4..5,
                kind: Conflict,
            },
        ]
    );

    let nothing_common = ThreeWay::new(None, "a".into(), "b\n".into());
    assert_eq!(nothing_common.base.text(), "");
    assert_eq!(kinds(&nothing_common), [Conflict]);

    assert!(
        ThreeWay::new(None, "a\n".into(), "a\n".into())
            .chunks
            .is_empty()
    );
}

#[test]
fn ignored_whitespace_turns_conflicts_into_changes_and_loses_none() {
    let three_way = merge(
        "call(a)\n\nother\n",
        "    call(a)\n\nother\n",
        "call(b)\n\nother\n",
    );
    let chunk = &three_way.chunks[0];
    assert_eq!(three_way.kind(chunk, IgnoredWhitespace::None), Conflict);
    assert_eq!(
        three_way.kind(chunk, IgnoredWhitespace::Trimmed),
        OneSide(Right)
    );

    let same = merge("a\n", "x( y )\n", "x(y)\n");
    assert_eq!(
        same.kind(&same.chunks[0], IgnoredWhitespace::Trimmed),
        Conflict
    );
    assert_eq!(same.kind(&same.chunks[0], IgnoredWhitespace::All), Same);

    let indented = merge("a\nb\n", "a\n  b\n", "a\nb\n");
    assert_eq!(
        indented.kind(&indented.chunks[0], IgnoredWhitespace::All),
        OneSide(Left)
    );
}

#[test]
fn different_words_of_one_line_can_be_joined() {
    let three_way = merge(
        "fn run(first: u32) -> u32 {\n",
        "pub fn run(first: u32) -> u32 {\n",
        "fn run(first: u32) -> u64 {\n",
    );
    assert_eq!(kinds(&three_way), [Conflict]);
    assert_eq!(
        three_way.resolve_by_words(&three_way.chunks[0]).as_deref(),
        Some("pub fn run(first: u32) -> u64 {\n")
    );

    let same_word = merge("let a = 1;\n", "let a = 2;\n", "let a = 3;\n");
    assert_eq!(same_word.resolve_by_words(&same_word.chunks[0]), None);

    let neighbouring_words = merge("if a {\n", "if b {\n", "if a && c {\n");
    assert_eq!(
        neighbouring_words.resolve_by_words(&neighbouring_words.chunks[0]),
        None
    );

    let added = merge("", "left\n", "right\n");
    assert_eq!(added.resolve_by_words(&added.chunks[0]), None);
}

#[test]
fn changed_words_are_places_in_the_text() {
    let (old, new) = changed_words("größe = alt;", "größe = neu + alt;");
    assert!(old.is_empty());
    assert_eq!(new.len(), 1);
    assert_eq!("größe = neu + alt;"[new[0].clone()].trim(), "neu +");
}

/// Small random texts of few different lines hit the unusual cases.
#[test]
fn every_merge_can_give_each_of_its_texts_back() {
    let mut state = 0x2545_f491_u32;
    let mut random = |limit: u32| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state % limit
    };
    for _ in 0..3000 {
        let mut text = |length: u32| {
            let count = random(length);
            let mut text = (0..count)
                .map(|_| format!("{}\n", random(4)))
                .collect::<String>();
            if random(4) == 0 {
                text.pop();
            }
            text
        };
        let (base, left, right) = (text(9), text(9), text(9));
        let three_way = merge(&base, &left, &right);
        let context = format!("{base:?} {left:?} {right:?}");
        assert_eq!(three_way.base.text(), base);
        assert_eq!(
            composed(&three_way, |chunk| three_way.base_text_of(chunk).into()),
            base,
            "{context}"
        );
        for (side, expected) in [(Left, &left), (Right, &right)] {
            assert_eq!(
                &composed(&three_way, |chunk| three_way.text_of(chunk, side).into()),
                expected,
                "{context}"
            );
        }
        for chunk in &three_way.chunks {
            assert_eq!(
                chunk.is_changed_by(Left),
                three_way.text_of(chunk, Left) != three_way.base_text_of(chunk),
                "{context}"
            );
            assert_eq!(
                chunk.is_changed_by(Right),
                three_way.text_of(chunk, Right) != three_way.base_text_of(chunk),
                "{context}"
            );
        }
        for pair in three_way.chunks.windows(2) {
            assert!(pair[0].base.end < pair[1].base.start, "{context}");
        }
        assert_eq!(merged(&merge(&base, &left, &base)), left);
        assert_eq!(merged(&merge(&base, &base, &right)), right);
        assert_eq!(merged(&merge(&base, &left, &left)), left);

        let without_base = ThreeWay::new(None, left.clone(), right.clone());
        for (side, expected) in [(Left, &left), (Right, &right)] {
            assert_eq!(
                &composed(&without_base, |chunk| without_base
                    .text_of(chunk, side)
                    .into()),
                expected,
                "{context}"
            );
        }
    }
}

#[test]
fn a_file_is_only_resolved_wholly() {
    let merged = |base: &str, left: &str, right: &str| {
        ThreeWay::new(Some(base.into()), left.into(), right.into()).resolve_wholly()
    };
    // Different words of one line, a change of one side only, and the same change on both.
    assert_eq!(
        merged(
            "a x b\nkept\nsecond\nkept\nthird\nlast",
            "A x b\nkept\nSECOND\nkept\n3\nlast",
            "a x B\nkept\nsecond\nkept\n3\nlast",
        )
        .as_deref(),
        Some("A x B\nkept\nSECOND\nkept\n3\nlast")
    );
    // One conflict that needs a decision leaves the whole file alone.
    assert_eq!(
        merged(
            "a x b\nkept\nsecond\n",
            "A x b\nkept\nleft\n",
            "a x B\nkept\nright\n"
        ),
        None
    );
    assert_eq!(
        merged("same\n", "same\n", "same\n").as_deref(),
        Some("same\n")
    );
}
