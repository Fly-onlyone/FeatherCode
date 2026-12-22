#include "tree_sitter/parser.h"

enum TokenType { LINE_END };

void *tree_sitter_http_external_scanner_create(void) { return NULL; }

void tree_sitter_http_external_scanner_destroy(void *payload) { (void)payload; }

unsigned tree_sitter_http_external_scanner_serialize(void *payload, char *buffer) {
  (void)payload;
  (void)buffer;
  return 0;
}

void tree_sitter_http_external_scanner_deserialize(void *payload, const char *buffer, unsigned length) {
  (void)payload;
  (void)buffer;
  (void)length;
}

// The end of a line with the white space before it. The last line of a file ends without a line
// break, which a rule in grammar.js can't express.
bool tree_sitter_http_external_scanner_scan(void *payload, TSLexer *lexer, const bool *valid_symbols) {
  (void)payload;
  if (!valid_symbols[LINE_END]) {
    return false;
  }
  while (lexer->lookahead == ' ' || lexer->lookahead == '\t') {
    lexer->advance(lexer, false);
  }
  if (lexer->lookahead == '\r') {
    lexer->advance(lexer, false);
  }
  if (lexer->lookahead == '\n') {
    lexer->advance(lexer, false);
    lexer->result_symbol = LINE_END;
    return true;
  }
  if (lexer->eof(lexer)) {
    lexer->result_symbol = LINE_END;
    return true;
  }
  return false;
}
