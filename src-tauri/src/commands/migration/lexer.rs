/// SQL lexer and DDL-only policy validation for migration rehearsal and
/// deployment statements.
use crate::apperror::AppError;
use crate::db::types::Engine;

use super::MigrationStatementInput;

#[derive(Debug, PartialEq)]
pub(super) enum MigrationToken {
    Word(String),
    Number,
    Symbol(char),
    Other,
}

fn migration_word(tokens: &[MigrationToken], at: usize, expected: &str) -> bool {
    matches!(tokens.get(at), Some(MigrationToken::Word(word)) if word == expected)
}

pub(super) fn migration_tokens(engine: Engine, sql: &str) -> Result<Vec<MigrationToken>, AppError> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'-' && bytes.get(i + 1) == Some(&b'-')
            || c == b'#' && engine == Engine::Mysql
        {
            i += 1;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            if matches!(bytes.get(i + 2), Some(b'!') | Some(b'+')) {
                return Err(AppError::bad_request(
                    "executable comments are outside the rehearsal model",
                ));
            }
            i += 2;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                if engine == Engine::Postgres
                    && bytes[i] == b'/'
                    && bytes.get(i + 1) == Some(&b'*')
                {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if depth != 0 {
                return Err(AppError::bad_request("unterminated migration comment"));
            }
            continue;
        }
        if engine == Engine::Postgres
            && matches!(c, b'e' | b'E')
            && bytes.get(i + 1) == Some(&b'\'')
            && (i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric()
                    || matches!(bytes[i - 1], b'_' | b'$')))
        {
            i += 2;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    if i + 1 >= bytes.len() {
                        break;
                    }
                    i += 2;
                    continue;
                }
                if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(AppError::bad_request(
                    "unterminated quoted text in migration SQL",
                ));
            }
            tokens.push(MigrationToken::Other);
            continue;
        }
        if matches!(c, b'\'' | b'"' | b'`') {
            let quote = c;
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if engine == Engine::Mysql && quote != b'`' && bytes[i] == b'\\' {
                    if i + 1 >= bytes.len() {
                        break;
                    }
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    if bytes.get(i + 1) == Some(&quote) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(AppError::bad_request(
                    "unterminated quoted text in migration SQL",
                ));
            }
            tokens.push(MigrationToken::Other);
            continue;
        }
        if c == b'$' && engine == Engine::Postgres {
            let mut end = i + 1;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
            {
                end += 1;
            }
            if end < bytes.len() && bytes[end] == b'$' {
                let tag = &sql[i..=end];
                let content = end + 1;
                let Some(relative) = sql[content..].find(tag) else {
                    return Err(AppError::bad_request(
                        "unterminated dollar-quoted text in migration SQL",
                    ));
                };
                i = content + relative + tag.len();
                tokens.push(MigrationToken::Other);
                continue;
            }
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'$'))
            {
                i += 1;
            }
            tokens.push(MigrationToken::Word(sql[start..i].to_ascii_uppercase()));
            continue;
        }
        if c.is_ascii_digit() {
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            tokens.push(MigrationToken::Number);
            continue;
        }
        if c.is_ascii() {
            tokens.push(MigrationToken::Symbol(c as char));
        } else {
            tokens.push(MigrationToken::Other);
        }
        i += 1;
    }
    Ok(tokens)
}

pub(super) fn validate_rehearsal_statement(
    engine: Engine,
    sql: &str,
    input: &MigrationStatementInput,
) -> Result<(), AppError> {
    if !input.supported {
        return Err(AppError::bad_request(format!(
            "statement at line {} is not fully modeled",
            input.line
        )));
    }
    if !matches!(
        input.kind.as_str(),
        "create-table" | "alter-table" | "drop-table" | "create-index" | "drop-index"
    ) {
        return Err(AppError::bad_request(format!(
            "statement kind {} is not allowed in rehearsal",
            input.kind
        )));
    }
    let tokens = migration_tokens(engine, sql)?;
    if tokens
        .iter()
        .any(|token| matches!(token, MigrationToken::Symbol('.')))
    {
        return Err(AppError::bad_request(format!(
            "statement at line {} contains a qualified object name; rehearsal statements must stay unqualified inside scratch",
            input.line,
        )));
    }
    for forbidden in [
        "SELECT", "INSERT", "DELETE", "MERGE", "CALL", "DO", "EXEC", "EXECUTE", "COPY", "GRANT",
        "REVOKE", "TRUNCATE", "USE",
    ] {
        if tokens
            .iter()
            .any(|token| matches!(token, MigrationToken::Word(word) if word == forbidden))
        {
            return Err(AppError::bad_request(format!(
                "statement at line {} contains {forbidden}, outside the DDL-only rehearsal model",
                input.line,
            )));
        }
    }
    let create_table = migration_word(&tokens, 0, "CREATE")
        && (migration_word(&tokens, 1, "TABLE")
            || migration_word(&tokens, 1, "TEMPORARY") && migration_word(&tokens, 2, "TABLE"));
    let alter_table =
        migration_word(&tokens, 0, "ALTER") && migration_word(&tokens, 1, "TABLE");
    let drop_table = migration_word(&tokens, 0, "DROP")
        && (migration_word(&tokens, 1, "TABLE")
            || migration_word(&tokens, 1, "TEMPORARY") && migration_word(&tokens, 2, "TABLE"));
    let create_index = migration_word(&tokens, 0, "CREATE")
        && (migration_word(&tokens, 1, "INDEX")
            || migration_word(&tokens, 1, "UNIQUE") && migration_word(&tokens, 2, "INDEX"));
    let drop_index = migration_word(&tokens, 0, "DROP") && migration_word(&tokens, 1, "INDEX");
    let shape_matches = match input.kind.as_str() {
        "create-table" => create_table,
        "alter-table" => alter_table,
        "drop-table" => drop_table,
        "create-index" => create_index,
        "drop-index" => drop_index,
        _ => false,
    };
    if !shape_matches {
        return Err(AppError::bad_request(format!(
            "statement at line {} does not match its reviewed {} shape",
            input.line, input.kind,
        )));
    }
    Ok(())
}
