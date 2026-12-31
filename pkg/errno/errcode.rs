pub const ERR_DB_CREATE_EXISTS: i32 = 1007;
pub const ERR_DB_DROP_EXISTS: i32 = 1008;
pub const ERR_NO_DB: i32 = 1046;
pub const ERR_BAD_DB: i32 = 1049;
pub const ERR_TABLE_EXISTS: i32 = 1050;
/// TiDB `ErrTTLUnsupportedPKType`: a clustered primary key containing FLOAT /
/// DOUBLE columns cannot use TTL (8153).
pub const ERR_TTL_UNSUPPORTED_PK_TYPE: i32 = 8153;
/// TiDB `ErrAsOf`: a stale read (`AS OF TIMESTAMP`) whose timestamp cannot be
/// resolved, e.g. an explicit `NULL` operand (8135).
pub const ERR_AS_OF: i32 = 8135;
/// MySQL `ER_BAD_TABLE_ERROR`: `DROP TABLE` naming a VIEW (1051).
pub const ERR_BAD_TABLE: i32 = 1051;
pub const ERR_PARSE_ERROR: i32 = 1064;
/// MySQL `ER_NONUNIQ_TABLE` (1066): duplicate table/alias in a FROM clause.
pub const ERR_NONUNIQ_TABLE: i32 = 1066;
/// MySQL `ER_DERIVED_MUST_HAVE_ALIAS` (1248): derived table without alias.
pub const ERR_DERIVED_MUST_HAVE_ALIAS: i32 = 1248;
/// MySQL `ER_ILLEGAL_VALUE_FOR_TYPE`: a numeric literal that overflows the
/// double range (`Illegal double '…' value found during parsing`), 1367.
pub const ERR_ILLEGAL_VALUE_FOR_TYPE: i32 = 1367;
pub const ERR_UNKNOWN_TABLE: i32 = 1109;
/// MySQL `ER_WRONG_DB_NAME`: `[db.]table.column` names a database other than
/// the target (`Incorrect database name '…'`), 1102.
pub const ERR_WRONG_DB_NAME: i32 = 1102;
/// MySQL `ER_WRONG_TABLE_NAME`: `[db.]table.column` names a table other than
/// the target (`Incorrect table name '…'`), 1103.
pub const ERR_WRONG_TABLE_NAME: i32 = 1103;
pub const ERR_BAD_FIELD: i32 = 1054;
/// Column name collides across join inputs (`Column 'a' in from clause is ambiguous`).
pub const ERR_AMBIGUOUS_COLUMN: i32 = 1052;
pub const ERR_WRONG_FIELD_WITH_GROUP: i32 = 1055;
pub const ERR_NO_SUCH_TABLE: i32 = 1146;
/// MySQL `ER_ROW_IS_REFERENCED_2`: deleting a parent row still referenced by a
/// child foreign key (1451).
pub const ERR_ROW_IS_REFERENCED_2: i32 = 1451;
/// MySQL `ER_NO_REFERENCED_ROW_2`: a child row's key has no parent row (1452).
pub const ERR_NO_REFERENCED_ROW_2: i32 = 1452;
/// MySQL `ER_DATETIME_FUNCTION_OVERFLOW`: a date/time function produced a
/// value outside the supported range (1441).
pub const ERR_DATETIME_FUNCTION_OVERFLOW: i32 = 1441;
/// MySQL `ER_INVALID_ON_UPDATE` (1294): `ON UPDATE` on a non-temporal column
/// or a `CURRENT_TIMESTAMP` whose fsp differs from the column's.
pub const ERR_INVALID_ON_UPDATE: i32 = 1294;
/// MySQL `ER_TOO_MANY_KEYS` (1069): more than 64 keys on one table.
pub const ERR_TOO_MANY_KEYS: i32 = 1069;
/// MySQL `ER_TOO_MANY_FIELDS` (1117): more than 1017 columns on one table.
pub const ERR_TOO_MANY_FIELDS: i32 = 1117;
/// MySQL `ER_M_BIGGER_THAN_D` (1427): `FLOAT/DOUBLE/DECIMAL(M,D)` with
/// `M < D`.
pub const ERR_M_BIGGER_THAN_D: i32 = 1427;
/// MySQL `ER_CANT_REMOVE_ALL_FIELDS` (1090): dropping the last visible column
/// of a table.
pub const ERR_CANT_REMOVE_ALL_FIELDS: i32 = 1090;
/// MySQL `ER_WRONG_AUTO_KEY` (1075): a table defines more than one
/// `AUTO_INCREMENT` column.
pub const ERR_WRONG_AUTO_KEY: i32 = 1075;
/// MySQL `ER_WRONG_NAME_FOR_INDEX` (1280): a secondary index named `PRIMARY`
/// (`Incorrect index name '…'`).
pub const ERR_WRONG_NAME_FOR_INDEX: i32 = 1280;
/// MySQL `ER_TABLE_MUST_HAVE_COLUMNS` (1113): `CREATE TABLE` without columns
/// or a DDL that drops the last remaining column.
pub const ERR_TABLE_MUST_HAVE_COLUMNS: i32 = 1113;
/// MySQL `ER_WRONG_FK_DEF` (1239): malformed `FOREIGN KEY` definition, e.g. the
/// local and referenced column lists have different lengths.
pub const ERR_WRONG_FK_DEF: i32 = 1239;
pub const ERR_UNKNOWN_ERROR: i32 = 1105;
pub const ERR_WRONG_VALUE_COUNT: i32 = 1058;
/// MySQL `ER_WRONG_VALUE_COUNT_ON_ROW`: VALUES arity differs from the columns.
pub const ERR_WRONG_VALUE_COUNT_ON_ROW: i32 = 1136;
pub const ERR_BAD_NULL: i32 = 1048;
pub const ERR_DUP_ENTRY: i32 = 1062;
/// MySQL `ER_RECORD_FILE_FULL`: a temporary table grew past
/// `tidb_tmp_table_max_size` (`The table '…' is full`), 1114.
pub const ERR_RECORD_FILE_FULL: i32 = 1114;
pub const ERR_DATA_OUT_OF_RANGE: i32 = 1690;
pub const ERR_TRUNCATED_WRONG_VALUE: i32 = 1292;
/// MySQL `ER_WRONG_VALUE_FOR_TYPE` (1411): `STR_TO_DATE` rejects a value under
/// `NO_ZERO_DATE`.
pub const ERR_WRONG_VALUE_FOR_TYPE: i32 = 1411;
/// TiDB's vectorized CAST warning for a `strconv` syntax/range error while
/// parsing a constant temporal string (const-folded `CAST(<literal> AS DATE)`).
pub const ERR_TRUNCATED_WRONG_VALUE_CAST: i32 = 8034;
/// MySQL `ER_DUPLICATED_VALUE_IN_TYPE`: duplicate member in ENUM/SET (1291).
pub const ERR_DUPLICATED_VALUE_IN_TYPE: i32 = 1291;
/// TiDB `ErrTableOptionUnionUnsupported`: MERGE `UNION=(...)` table option.
pub const ERR_TABLE_OPTION_UNION_UNSUPPORTED: i32 = 8232;
/// TiDB `ErrTableOptionInsertMethodUnsupported`: `INSERT_METHOD` table option.
pub const ERR_TABLE_OPTION_INSERT_METHOD_UNSUPPORTED: i32 = 8233;
/// TiDB `ErrUnsupportedOnCacheTable`: the operation is not allowed on a table
/// declared `CACHE` (`'Alter Table' is unsupported on cache tables.`), 8242.
pub const ERR_UNSUPPORTED_ON_CACHE_TABLE: i32 = 8242;
/// TiDB `ErrColumnReferencedByPartialIndex`: a column used by a partial index
/// predicate cannot be dropped, changed or modified, 8272.
pub const ERR_COLUMN_REFERENCED_BY_PARTIAL_INDEX: i32 = 8272;
/// MySQL `ER_TRUNCATED_WRONG_VALUE_FOR_FIELD`: a value that cannot be
/// converted to the column's type (`Incorrect bigint value: '…'`), 1366.
pub const ERR_TRUNCATED_WRONG_VALUE_FOR_FIELD: i32 = 1366;
/// MySQL `ER_WARN_DATA_OUT_OF_RANGE`: value outside the target type's range (1264).
pub const ERR_WARN_DATA_OUT_OF_RANGE: i32 = 1264;
/// MySQL `ER_WARN_DATA_TRUNCATED`: invalid ENUM/SET member coerced to `''`.
pub const ERR_WARN_DATA_TRUNCATED: i32 = 1265;
/// MySQL `ER_DATA_TOO_LONG`: value wider than the column (e.g. `9` into
/// `BIT(3)`), 1406.
pub const ERR_DATA_TOO_LONG: i32 = 1406;
/// MySQL `ER_WARN_ALLOWED_PACKET_OVERFLOWED`: a function result exceeds
/// `max_allowed_packet` (1301).
pub const ERR_ALLOWED_PACKET_OVERFLOWED: i32 = 1301;
/// MySQL `ER_NOT_SUPPORTED_YET`-adjacent warning TiDB raises for a FULLTEXT
/// index, which InnoDB cannot store (1214).
pub const ERR_WARN_TABLE_TYPE_NOT_SUPPORT_FULLTEXT: i32 = 1214;
/// MySQL `ER_AUTOINC_READ_FAILED` (1467): the auto-increment allocator ran out
/// of values for the column type.
pub const ERR_AUTOINC_READ_FAILED: i32 = 1467;
/// TiDB: timestamp falls in a DST transition gap.
pub const ERR_TIMESTAMP_IN_DST_TRANSITION: i32 = 8179;
/// TiDB `ErrMemoryExceedForQuery`: statement exceeded `tidb_mem_quota_query`.
pub const ERR_MEMORY_EXCEEDED: i32 = 8175;
pub const ERR_UNKNOWN_FUNCTION: i32 = 1305;
/// TiDB `ErrInvalidJSONText`: malformed JSON document (3140).
pub const ERR_INVALID_JSON_TEXT: i32 = 3140;
/// TiDB `ErrInvalidJSONTextInParam`: malformed JSON passed to a function (3141).
pub const ERR_INVALID_JSON_TEXT_IN_PARAM: i32 = 3141;
/// TiDB `ErrInvalidJSONPath`: malformed JSON path (3143).
pub const ERR_INVALID_JSON_PATH: i32 = 3143;
/// TiDB `ErrInvalidJSONCharset`: binary string passed where JSON text is required (3144).
pub const ERR_INVALID_JSON_CHARSET: i32 = 3144;
/// TiDB `ErrInvalidJSONPathArrayRange` / wildcard in unsupported context (3149).
pub const ERR_INVALID_JSON_PATH_ARRAY_RANGE: i32 = 3149;
/// TiDB `ErrJSONDocumentNullKey`: NULL member name (3158).
pub const ERR_JSON_DOCUMENT_NULL_KEY: i32 = 3158;
/// TiDB `ErrJSONDocumentTooDeep`: document exceeds maximum depth (3157).
pub const ERR_JSON_DOCUMENT_TOO_DEEP: i32 = 3157;
/// TiDB `ErrInvalidJSONPathInContext`: path '$' not allowed (3153).
pub const ERR_INVALID_JSON_PATH_IN_CONTEXT: i32 = 3153;
/// TiDB `ErrInvalidJSONOneOrAll`: oneOrAll argument must be one/all (3154).
pub const ERR_INVALID_JSON_ONE_OR_ALL: i32 = 3154;
/// TiDB `ErrInvalidJSONSchema`: invalid schema for JSON_SCHEMA_VALID (3853).
pub const ERR_INVALID_JSON_SCHEMA: i32 = 3853;
/// TiDB `ErrInvalidDataTypeForCastAsArray`: `CAST` to an `ARRAY` of a non-JSON
/// argument (3146).
pub const ERR_INVALID_DATA_TYPE_FOR_CAST_AS_ARRAY: i32 = 3146;
/// TiDB `ErrValueOutOfRangeForExprIndex`: multi-valued index element outside
/// the target type's range (3752).
pub const ERR_VALUE_OUT_OF_RANGE_FOR_EXPR_INDEX: i32 = 3752;
/// TiDB `ErrInvalidJSONValueForCast`: multi-valued index element cannot be
/// cast to the array element type (3903).
pub const ERR_INVALID_JSON_VALUE_FOR_CAST: i32 = 3903;
/// TiDB `ErrDataTooLongForExprIndex`: multi-valued string element exceeds the
/// declared CHAR/BINARY length (3907).
pub const ERR_DATA_TOO_LONG_FOR_EXPR_INDEX: i32 = 3907;
pub const ERR_WRONG_ARGUMENTS: i32 = 1210;
/// MySQL `ER_WRONG_TYPE_FOR_VAR`: a variable assignment operand has the wrong
/// type (e.g. a non-numeric `tidb_read_staleness`).
pub const ERR_WRONG_TYPE_FOR_VAR: i32 = 1232;
/// MySQL `ER_VAR_CANT_BE_READ`: assignment to a read-only system variable.
pub const ERR_VAR_CANT_BE_READ: i32 = 1238;
/// MySQL `ER_GLOBAL_VARIABLE`: a global-only system variable assigned at
/// session scope (`SET @@session.x = …`).
pub const ERR_GLOBAL_VARIABLE: i32 = 1229;
pub const ERR_UNSUPPORTED: i32 = 1235;
/// TiDB `ErrUnsupportedPs`: `PREPARE` of a command the binary protocol cannot
/// carry (`EXECUTE`, `DEALLOCATE`, a nested `PREPARE`, `LOAD DATA`, …) (1295).
pub const ERR_UNSUPPORTED_PS: i32 = 1295;
/// TiDB `ErrPartitionFunctionIsNotAllowed`: a partition expression uses a
/// function/operator that is not permitted (1564).
pub const ERR_PARTITION_FUNCTION_IS_NOT_ALLOWED: i32 = 1564;
/// TiDB `ErrPartitionConstDomain`: a RANGE bound is outside an unsigned
/// partitioning function's domain (1563).
pub const ERR_PARTITION_CONST_DOMAIN: i32 = 1563;
pub const ERR_DIVISION_BY_ZERO: i32 = 1365;
pub const ERR_INVALID_KEY: i32 = 6100;
pub const ERR_INVALID_RECORD_KEY: i32 = 6101;
pub const ERR_INVALID_INDEX_KEY: i32 = 6102;
pub const ERR_WRITE_CONFLICT: i32 = 9007;
pub const ERR_LOCK_WAIT_TIMEOUT: i32 = 1205;
/// MySQL `ER_TABLE_NOT_LOCKED_FOR_WRITE`: `UPDATE` on a READ-locked table.
pub const ERR_TABLE_NOT_LOCKED_FOR_WRITE: i32 = 1099;
pub const ERR_LOCK_NOWAIT: i32 = 3572;
pub const ERR_LOCK_DEADLOCK: i32 = 1213;
pub const ERR_SUBQUERY_NO_1_ROW: i32 = 1242;
/// Row constructor used where a single column is required (MySQL 1241).
pub const ERR_OPERAND_COLUMNS: i32 = 1241;
pub const ERR_WRONG_NUMBER_OF_COLUMNS_IN_SELECT: i32 = 1222;
/// MySQL `ER_WRONG_USAGE`: e.g. per-arm LIMIT without parentheses in UNION.
pub const ERR_INCORRECT_USAGE: i32 = 1221;
/// CTE / derived / VIEW: SELECT list vs column names list (MySQL ER_VIEW_WRONG_LIST).
pub const ERR_VIEW_WRONG_LIST: i32 = 1353;
pub const ERR_DUP_FIELDNAME: i32 = 1060;
/// MySQL `ER_FIELD_SPECIFIED_TWICE`: `INSERT … (c1, c1)` / duplicate SET targets.
pub const ERR_FIELD_SPECIFIED_TWICE: i32 = 1110;
pub const ERR_DUP_KEYNAME: i32 = 1061;
pub const ERR_CANT_DROP_FIELD_OR_KEY: i32 = 1091;
/// MySQL `ER_KEY_DOES_NOT_EXIST`: `ALTER TABLE … RENAME INDEX` names a key
/// that is not defined on the table (TiDB `ErrKeyDoesNotExist`).
pub const ERR_KEY_DOES_NOT_EXIST: i32 = 1176;
/// MySQL `ER_FORBID_SCHEMA_CHANGE`: a view cannot move to another schema
/// (TiDB `ErrForbidSchemaChange`, used by `RENAME TABLE`).
pub const ERR_FORBID_SCHEMA_CHANGE: i32 = 1450;
/// MySQL `ER_CANNOT_ADD_FOREIGN`: a foreign key cannot be created (temporary
/// table, or the constraint itself is invalid).
pub const ERR_CANNOT_ADD_FOREIGN: i32 = 1215;
/// MySQL `ER_FK_DUP_NAME`: two foreign keys share a constraint name.
pub const ERR_FK_DUP_NAME: i32 = 1826;
/// TiDB `ErrDependentByForeignKey`: a column needed by a local foreign key
/// cannot be dropped.
pub const ERR_DEPENDENT_BY_FOREIGN_KEY: i32 = 1828;
/// TiDB `ErrForeignKeyColumnCannotChange`: the referencing (child) column of a
/// foreign key cannot keep its definition under the requested change.
pub const ERR_FK_COLUMN_CANNOT_CHANGE: i32 = 1832;
/// TiDB `ErrDropIndexNeededInForeignKey`: an index that a foreign key (added
/// by the same ALTER) relies on cannot be dropped.
pub const ERR_DROP_INDEX_NEEDED_IN_FK: i32 = 1553;
/// TiDB `ErrCannotDropOrTruncateReferencedByFK`: a table still referenced by
/// another table's foreign key cannot be dropped.
pub const ERR_CANNOT_DROP_TABLE_REFERENCED_BY_FK: i32 = 3730;
/// TiDB `ErrForeignKeyColumnCannotChangeChild`: the referenced (parent) column
/// cannot change because a child table's foreign key depends on it.
pub const ERR_FK_COLUMN_CANNOT_CHANGE_CHILD: i32 = 1833;
/// TiDB `ErrDependentByReferencedTable`: a column referenced by another
/// table's foreign key cannot be dropped.
pub const ERR_DEPENDENT_BY_REFERENCED_TABLE: i32 = 1829;
/// MySQL `ER_UNSUPPORTED_DDL_OPERATION` (TiDB `ErrUnsupportedDDLOperation`).
pub const ERR_UNSUPPORTED_DDL_OPERATION: i32 = 8200;
pub const ERR_NO_PARTITION_FOR_GIVEN_VALUE: i32 = 1526;
/// TiDB `ErrColumnHasExprIndexDependent`: a column used by an expression
/// index key part cannot be dropped or renamed.
pub const ERR_COLUMN_HAS_EXPRESSION_INDEX_DEPENDENT: i32 = 3837;
/// MySQL `ER_UNKNOWN_PARTITION`: named partition does not exist (1735).
pub const ERR_UNKNOWN_PARTITION: i32 = 1735;
/// TiDB `ErrRowDoesNotMatchGivenPartitionSet` (`INSERT ... PARTITION` skip).
pub const ERR_ROW_DOES_NOT_MATCH_GIVEN_PARTITION_SET: i32 = 1748;
pub const ERR_ACCESS_DENIED_ERROR: i32 = 1045;
pub const ERR_DBACCESS_DENIED_ERROR: i32 = 1044;
pub const ERR_TABLEACCESS_DENIED_ERROR: i32 = 1142;
/// MySQL `ER_SPECIFIC_ACCESS_DENIED_ERROR`: a global/dynamic privilege check
/// failed (`Access denied; you need (at least one of) the %s privilege(s)`).
pub const ERR_SPECIFIC_ACCESS_DENIED_ERROR: i32 = 1227;
/// MySQL `ER_CANT_CREATE_USER_WITH_GRANT`: `WITH GRANT OPTION` needs the
/// GRANT OPTION privilege (1410).
pub const ERR_CANT_CREATE_USER_WITH_GRANT: i32 = 1410;
/// MySQL `ER_COLUMNACCESS_DENIED_ERROR`: the user may not use a specific
/// column for the statement's command (1143).
pub const ERR_COLUMNACCESS_DENIED_ERROR: i32 = 1143;
/// MySQL `ER_ILLEGAL_GRANT_FOR_TABLE`: privilege not valid at the granted
/// level, e.g. `GRANT CREATE TEMPORARY TABLES ON db.t` (1144).
pub const ERR_ILLEGAL_GRANT_FOR_TABLE: i32 = 1144;
/// TiDB `ErrViewNoExplain`: EXPLAIN/SHOW on a VIEW without the needed
/// privileges on the view / underlying tables.
pub const ERR_VIEW_NO_EXPLAIN: i32 = 1345;
/// TiDB `ErrTableLocked`: a DML/DDL touched a table another session holds
/// under `LOCK TABLES`.
pub const ERR_TABLE_LOCKED: i32 = 8020;
pub const ERR_INFO_SCHEMA_EXPIRED: i32 = 8027;
pub const ERR_INFO_SCHEMA_CHANGED: i32 = 8028;
pub const ERR_UNKNOWN_STMT_HANDLER: i32 = 1243;
/// TiDB `ErrPreparedStmtNotFound`: `EXECUTE name` when the session has no
/// such prepared statement (8111). Distinct from MySQL's COM_STMT 1243.
pub const ERR_PREPARED_STMT_NOT_FOUND: i32 = 8111;
pub const ERR_UNKNOWN_CHARACTER_SET: i32 = 1115;
pub const ERR_UNKNOWN_COLLATION: i32 = 1273;
/// MySQL `ER_COLLATION_CHARSET_MISMATCH`: a COLLATE names a collation that
/// does not belong to the declared CHARACTER SET (1253).
pub const ERR_COLLATION_CHARSET_MISMATCH: i32 = 1253;
/// MySQL `ER_CONFLICTING_DECLARATIONS`: COLLATE before CHARSET names a
/// different charset than CHARSET (1302).
pub const ERR_CONFLICTING_DECLARATIONS: i32 = 1302;
pub const ERR_WRONG_OBJECT: i32 = 1347;
pub const ERR_VIEW_CHECK_FAILED: i32 = 1369;
/// TiDB `ErrViewSelectVariable`: a VIEW SELECT references a variable or
/// parameter (1351).
pub const ERR_VIEW_SELECT_VARIABLE: i32 = 1351;
/// MySQL `ER_TOO_LONG_IDENT`: identifier longer than 64 characters (1059).
pub const ERR_IDENTIFIER_TOO_LONG: i32 = 1059;
/// MySQL `ER_VIEW_INVALID`: a VIEW definition references tables/columns that
/// no longer exist (1356).
pub const ERR_VIEW_INVALID_TABLE: i32 = 1356;
/// TiDB `ErrDefinerTooLong`: VIEW definer user > 32 or host > 255 chars (1470).
pub const ERR_DEFINER_TOO_LONG: i32 = 1470;
/// VIEW WITH CHECK OPTION is invalid for ALGORITHM=TEMPTABLE (MySQL 1471).
pub const ERR_VIEW_INVALID: i32 = 1471;
/// TiDB `ErrViewRecursive`: a VIEW definition references itself (1462).
pub const ERR_VIEW_RECURSIVE: i32 = 1462;
pub const ERR_CANT_EXECUTE_IN_READ_ONLY_TRANSACTION: i32 = 1792;
/// TiDB `ErrCTEMaxRecursionDepth`: recursive CTE exceeded @@cte_max_recursion_depth.
pub const ERR_CTE_MAX_RECURSION_DEPTH: i32 = 3636;
/// TiDB `ErrSequenceRunOut`: `NEXTVAL` walked past the sequence's range (4135).
pub const ERR_SEQUENCE_RUN_OUT: i32 = 4135;
/// TiDB `ErrSequenceInvalidData`: sequence options disagree, e.g. a
/// non-positive cache size (4136).
pub const ERR_SEQUENCE_INVALID_DATA: i32 = 4136;
/// TiDB `ErrUnknownSequence`: DROP/SHOW/ALTER/NEXTVAL of a missing sequence
/// (4139).
pub const ERR_UNKNOWN_SEQUENCE: i32 = 4139;
/// TiDB `ErrUnsupportedSequenceDefaultValue`: `DEFAULT NEXTVAL(seq)` on a
/// column type that cannot hold an integer sequence value (8228).
pub const ERR_UNSUPPORTED_SEQUENCE_DEFAULT_VALUE: i32 = 8228;
/// TiDB `ErrUnsupportedUsingSequenceAsDefaultValue`: a sequence default added
/// together with the column by ALTER TABLE (8230).
pub const ERR_UNSUPPORTED_USING_SEQUENCE_AS_DEFAULT_VALUE: i32 = 8230;
/// TiDB `ErrInvalidSplitRegionRanges`: `SPLIT TABLE`/`SPLIT REGION` bounds are
/// empty or inverted, or the computed region step is too small (8212).
pub const ERR_INVALID_SPLIT_REGION_RANGES: i32 = 8212;
/// TiDB `ErrFunctionalIndexOnJSONOrGeometryFunction`.
pub const ERR_FUNCTIONAL_INDEX_ON_JSON_OR_GEOMETRY_FUNCTION: i32 = 3753;
/// TiDB `ErrPrimaryKeyOnExprColumn`: `PRIMARY KEY ((a + b))`.
pub const ERR_PRIMARY_KEY_ON_EXPR_COLUMN: i32 = 3756;
/// TiDB `ErrFunctionalIndexOnField`: expression index over a disallowed function.
pub const ERR_FUNCTIONAL_INDEX_ON_FIELD: i32 = 3758;
/// TiDB `ErrFunctionalIndexOnBlob`: the storage engine cannot index the expr.
pub const ERR_FUNCTIONAL_INDEX_ON_BLOB: i32 = 3761;
/// TiDB `ErrFunctionalIndexOnBlob` proper (3757): an expression index part whose
/// result is a length-less BLOB/TEXT (`b->>'$.a'`, `json_pretty(b)`).
pub const ERR_FUNCTIONAL_INDEX_ON_BLOB_RESULT: i32 = 3757;
/// TiDB `ErrFunctionalIndexRowValueIsNotAllowed`: `KEY k (((j, j)))`.
pub const ERR_FUNCTIONAL_INDEX_ROW_VALUE_IS_NOT_ALLOWED: i32 = 3800;
/// TiDB `ErrNonUpdatableTable`: the UPDATE/DELETE target is a view, sequence
/// or derived table (`The target table v of the UPDATE is not updatable`).
pub const ERR_NON_UPDATABLE_TABLE: i32 = 1288;
/// TiDB `ErrInvalidRequiresSingleReference`: the recursive part of a recursive
/// CTE references the CTE table more than once, or inside a subquery.
pub const ERR_INVALID_REQUIRES_SINGLE_REFERENCE: i32 = 3577;
/// TiDB `ErrCTERecursiveRequiresNonRecursiveFirst`: the recursive CTE body does
/// not start with non-recursive blocks (or a later block skips the CTE).
pub const ERR_CTE_RECURSIVE_REQUIRES_NONRECURSIVE_FIRST: i32 = 3574;
/// TiDB `ErrCTERecursiveForbiddenJoinOrder`: the recursive table sits in the
/// right argument of a LEFT JOIN (or is forced non-first by a hint).
pub const ERR_CTE_RECURSIVE_FORBIDDEN_JOIN_ORDER: i32 = 3576;
/// TiDB `ErrCTERecursiveForbiddenOperator`: the recursive query block contains
/// an aggregation or a window function.
pub const ERR_CTE_RECURSIVE_FORBIDDEN_OPERATOR: i32 = 3575;
/// TiDB `ErrMultiUpdateKeyConflict`: the same table is updated under two
/// aliases and one of them assigns the primary key / partition key (1706).
pub const ERR_MULTI_UPDATE_KEY_CONFLICT: i32 = 1706;
/// TiDB `ErrNonDefaultValueForGeneratedColumn`: `UPDATE t SET gen_col = 6`
/// (only `DEFAULT` / `DEFAULT(gen_col)` may recompute it).
pub const ERR_NON_DEFAULT_VALUE_FOR_GENERATED_COLUMN: i32 = 3105;
/// TiDB `ErrUnsupportedOnGeneratedColumn`: an ALTER on a column referenced by
/// a generated column (`MODIFY a bigint` → 3106).
pub const ERR_UNSUPPORTED_ON_GENERATED_COLUMN: i32 = 3106;
/// TiDB `ErrDependentByGeneratedColumn`: DROP / CHANGE / RENAME of a column a
/// generated column depends on.
pub const ERR_DEPENDENT_BY_GENERATED_COLUMN: i32 = 3108;
/// TiDB `ErrDependentByPartitionFunctional`: the column is used by the
/// partitioning expression, so it cannot be dropped or renamed.
pub const ERR_DEPENDENT_BY_PARTITION_FUNCTIONAL: i32 = 3855;
/// TiDB `ErrTooBigDisplayWidth`: `BIT(65)` / `INT(0)` — the declared display
/// width is outside `[1, type max]`.
pub const ERR_TOO_BIG_DISPLAYWIDTH: i32 = 1439;
/// MySQL `ER_TOO_BIG_PRECISION`: `CAST(x AS TIME(31))` — temporal fractional
/// precision above 6.
pub const ERR_TOO_BIG_PRECISION: i32 = 1426;
/// MySQL `ER_TOO_BIG_FIELDLENGTH`: `VARCHAR`/`VARBINARY` longer than the
/// 65535-byte row limit in strict mode (TiDB `ErrTooBigFieldLength`).
pub const ERR_TOO_BIG_FIELDLENGTH: i32 = 1074;
/// MySQL `ER_AUTO_CONVERT`: an over-long `VARCHAR`/`VARBINARY` silently widens
/// to `TEXT`/`BLOB` outside strict mode (TiDB `ErrAutoConvert`).
pub const ERR_AUTO_CONVERT: i32 = 1246;
/// TiDB `ErrForeignKeyCannotUseVirtualColumn`: a foreign key (on either side)
/// may not reference a virtual generated column.
pub const ERR_FK_CANNOT_USE_VIRTUAL_COLUMN: i32 = 3733;
/// TiDB `ErrWrongFKOptionForGeneratedColumn`: `ON UPDATE CASCADE` / `ON DELETE
/// SET NULL` (and friends) on a generated column.
pub const ERR_WRONG_FK_OPTION_FOR_GENERATED_COLUMN: i32 = 3104;
/// MySQL `ER_TOO_LONG_TABLE_COMMENT`: table comment over 2048 bytes.
pub const ERR_TOO_LONG_TABLE_COMMENT: i32 = 1628;
/// MySQL `ER_TOO_LONG_FIELD_COMMENT`: column comment over 1024 bytes.
pub const ERR_TOO_LONG_FIELD_COMMENT: i32 = 1629;
/// MySQL `ER_TOO_LONG_INDEX_COMMENT`: index comment over 1024 bytes.
pub const ERR_TOO_LONG_INDEX_COMMENT: i32 = 1688;
/// MySQL `ER_TOO_LONG_TABLE_PARTITION_COMMENT`: partition comment over 1024
/// bytes.
pub const ERR_TOO_LONG_TABLE_PARTITION_COMMENT: i32 = 1793;
/// TiDB `ErrCannotConvertString`: binary bytes that are not valid utf8mb4
/// (`CAST(0xFFFFFF AS CHAR)`).
pub const ERR_CANNOT_CONVERT_STRING: i32 = 3854;
/// TiDB `ErrCheckConstraintIsNotBool`: a `CHECK` expression whose type is not
/// boolean (`CHECK (a)`, `CHECK (1 + 1)`).
pub const ERR_CHECK_CONSTRAINT_IS_NOT_BOOL: i32 = 3812;
/// TiDB `ErrColumnCheckConstraintRefersOtherColumn`: a column-level `CHECK`
/// names a column other than the one it is attached to.
pub const ERR_COLUMN_CHECK_CONSTRAINT_REFERS_OTHER_COLUMN: i32 = 3813;
/// TiDB `ErrCheckConstraintContainsDisallowedFunction`: a `CHECK` expression
/// calls a non-deterministic / session function such as `NOW()` (3814).
pub const ERR_CHECK_CONSTRAINT_CONTAINS_DISALLOWED_FUNCTION: i32 = 3814;
/// TiDB `ErrCheckConstraintContainsSubquery`: a `CHECK` expression contains a
/// subquery (3815).
pub const ERR_CHECK_CONSTRAINT_CONTAINS_SUBQUERY: i32 = 3815;
/// TiDB `ErrCheckConstraintContainsVariable`: a `CHECK` expression references a
/// user/system variable (3816).
pub const ERR_CHECK_CONSTRAINT_CONTAINS_VARIABLE: i32 = 3816;
/// TiDB `ErrCheckConstraintRefersAutoIncrementColumn`: a `CHECK` expression
/// references an `AUTO_INCREMENT` column (3818).
pub const ERR_CHECK_CONSTRAINT_REFERS_AUTO_INCREMENT_COLUMN: i32 = 3818;
/// TiDB `ErrCheckConstraintViolated`: a row violates an enforced `CHECK` (3819).
pub const ERR_CHECK_CONSTRAINT_VIOLATED: i32 = 3819;
/// TiDB `ErrCheckConstraintRefersNonExistingColumn`: a table-level `CHECK`
/// names a column the table does not have (3820).
pub const ERR_CHECK_CONSTRAINT_REFERS_NON_EXISTING_COLUMN: i32 = 3820;
/// TiDB `ErrDuplicateCheckConstraintName`: two `CHECK` constraints share a name
/// (case-insensitive, 3822).
pub const ERR_DUPLICATE_CHECK_CONSTRAINT_NAME: i32 = 3822;
/// TiDB `ErrCheckConstraintInFKReferAction`: a `CHECK` uses a column that a
/// foreign key's referential action has to update (3823).
pub const ERR_CHECK_CONSTRAINT_IN_FK_REFER_ACTION: i32 = 3823;
/// TiDB `ErrConstraintDoesNotExist`: `ALTER TABLE … DROP/ALTER CONSTRAINT`
/// names a constraint the table does not have (3940).
pub const ERR_CONSTRAINT_DOES_NOT_EXIST: i32 = 3940;
/// TiDB `ErrDropColumnWithCheckConstraint`: a column used by a `CHECK` cannot
/// be dropped or renamed (3959).
pub const ERR_DROP_COLUMN_WITH_CHECK_CONSTRAINT: i32 = 3959;
/// TiDB `ErrInvalidDefault`: a column default that is invalid for the column
/// type/precision (e.g. `TIMESTAMP` default `NOW(1)` for fsp 0).
pub const ERR_INVALID_DEFAULT: i32 = 1067;
/// TiDB `ErrTTLInvalidColumn`: the `TTL` expression column is missing or not
/// `DATETIME`/`DATE`/`TIMESTAMP`.
pub const ERR_TTL_INVALID_COLUMN: i32 = 8148;
/// TiDB `ErrTTLDropColumn`: a column used by the TTL config cannot be dropped.
pub const ERR_TTL_DROP_COLUMN: i32 = 8149;
/// TiDB `ErrTTLNoTTLConfig`: `TTL_ENABLE`/`TTL_JOB_INTERVAL` without `TTL`.
pub const ERR_TTL_NO_CONFIG: i32 = 8150;
/// TiDB `ErrTTLTemporaryTable`: `TTL` is not allowed on temporary tables.
pub const ERR_TTL_TEMPORARY_TABLE: i32 = 8151;
/// MySQL `ER_PRIMARY_CANT_HAVE_NULL`: a PRIMARY KEY column cannot be NULL (1171).
pub const ERR_PRIMARY_CANT_HAVE_NULL: i32 = 1171;
/// MySQL `ER_BLOB_USED_AS_KEY`: a BLOB/TEXT column cannot be a full index key
/// (1170).
pub const ERR_BLOB_USED_AS_KEY: i32 = 1170;
/// MySQL `ER_JSON_USED_AS_KEY`: a JSON column cannot be used in a key
/// specification (3152).
pub const ERR_JSON_USED_AS_KEY: i32 = 3152;
/// MySQL `ER_NO_DEFAULT_FOR_FIELD`: a strict insert supplies no value and the
/// column has no default (1364).
pub const ERR_FIELD_NOT_DEFAULT: i32 = 1364;
/// MySQL `ER_WRONG_KEY_COLUMN`: a key part has an invalid length, e.g. the
/// prefix length 0 in `KEY (b(0))` (1391).
pub const ERR_WRONG_KEY_COLUMN: i32 = 1391;
/// TiDB `ErrWrongKeyColumn`: the storage engine cannot index the column, e.g.
/// a key over `CHAR(0)` / `VARCHAR(0)` / `BINARY(0)` (1167).
pub const ERR_WRONG_STORAGE_ENGINE_KEY: i32 = 1167;
/// MySQL `ER_MULTIPLE_PRI_KEY`: a table declares a second PRIMARY KEY (1068).
pub const ERR_MULTIPLE_PRI_KEY: i32 = 1068;
/// TiDB `ErrKeyColumnDoesNotExits`: an index names a column the table does
/// not have (1072).
pub const ERR_KEY_COLUMN_DOES_NOT_EXIST: i32 = 1072;
/// MySQL `ER_WRONG_COLUMN_NAME`: an unusable column name (`_tidb_rowid` or a
/// trailing space), 1166.
pub const ERR_WRONG_COLUMN_NAME: i32 = 1166;
/// TiDB `ErrWrongSubKey`: an index prefix on a column that cannot carry one
/// (`KEY (i(3))` on an `INT`) or a prefix longer than the column (1089).
pub const ERR_WRONG_SUB_KEY: i32 = 1089;
/// TiDB `ErrTooLongKey`: an index key or prefix above the 3072-byte limit
/// (1071).
pub const ERR_TOO_LONG_KEY: i32 = 1071;
/// TiDB `ErrFKIncompatibleColumns`: an `ALTER` would make a foreign key's
/// referencing and referenced columns disagree on type (3780).
pub const ERR_FK_INCOMPATIBLE_COLUMNS: i32 = 3780;
/// TiDB `ErrTTLFKReferenced`: `TTL` is not allowed on a table that is
/// referenced by a foreign key.
pub const ERR_TTL_FK_REFERENCED: i32 = 8152;
/// TiDB `ErrTTLMultiSchemaChange`: TTL change cannot be combined with other
/// specs in one `ALTER TABLE`.
pub const ERR_TTL_MULTI_SCHEMA_CHANGE: i32 = 8200;
/// TiDB `ErrInvalidAutoRandom`: `AUTO_RANDOM` misuse (explicit insert with
/// `@@allow_auto_random_explicit_insert` off, invalid conversion, …).
pub const ERR_INVALID_AUTO_RANDOM: i32 = 8216;
/// TiDB `ErrGeneratedColumnFunctionIsNotAllowed` (3102).
pub const ERR_GENERATED_COLUMN_FUNCTION_NOT_ALLOWED: i32 = 3102;
/// TiDB `ErrGeneratedColumnRowValueIsNotAllowed` (3764): a generated-column
/// expression may not refer to a row value.
pub const ERR_GENERATED_COLUMN_ROW_VALUE_IS_NOT_ALLOWED: i32 = 3764;
/// TiDB `ErrWindowInvalidWindowFuncUse` (3593): a window function is not
/// allowed in a generated-column expression.
pub const ERR_WINDOW_INVALID_WINDOW_FUNC_USE: i32 = 3593;
/// TiDB `ErrGeneratedColumnRefAutoInc`: generated column references an
/// AUTO_INCREMENT column while `tidb_enable_auto_increment_in_generated` is off.
pub const ERR_GENERATED_COLUMN_REF_AUTO_INC: i32 = 3109;
/// TiDB `ErrColumnWithGeneratedDependencies`: a generated column's position
/// would break another generated column's dependency order (3107).
pub const ERR_COLUMN_WITH_GENERATED_DEPENDENCIES: i32 = 3107;
/// MySQL `ER_PK_INDEX_CANT_BE_INVISIBLE` (3522): the index that acts as the
/// table's primary key (an explicit `PRIMARY KEY` or TiDB's implicit primary
/// key, the first `UNIQUE` index whose columns are all `NOT NULL`) cannot be
/// marked invisible.
pub const ERR_PK_INDEX_CANT_BE_INVISIBLE: i32 = 3522;
/// TiDB `ErrFunctionalIndexOnAutoIncrementColumn` (3754).
pub const ERR_FUNCTIONAL_INDEX_ON_AUTO_INCREMENT: i32 = 3754;
/// TiDB `ErrUnsupportedModifyCharset` (8200): an existing column's character
/// set cannot be changed, e.g. `MODIFY c VARCHAR(10) CHARACTER SET gbk`.
pub const ERR_UNSUPPORTED_MODIFY_CHARSET: i32 = 8200;
/// TiDB `ErrAffinity` (8266): invalid `AFFINITY` table option, or an affinity
/// that the table kind (partitioned / non-partitioned / temporary) forbids.
pub const ERR_AFFINITY: i32 = 8266;
/// TiDB `ErrBDRRestrictedDDL` (8263, `HY000`): the DDL is rejected because the
/// cluster's BDR role restricts it (`ADMIN SET BDR ROLE primary|secondary`).
pub const ERR_BDR_RESTRICTED_DDL: i32 = 8263;
/// TiDB `ErrOptOnTemporaryTable` (8006): an option or operation that is not
/// supported on temporary tables, e.g. `CREATE GLOBAL BINDING` over one.
pub const ERR_OPT_ON_TEMPORARY_TABLE: i32 = 8006;
/// TiDB `ErrDropTableOnTemporaryTable` (8007): `DROP GLOBAL TEMPORARY TABLE`
/// may only name global temporary tables.
pub const ERR_DROP_TABLE_ON_TEMPORARY_TABLE: i32 = 8007;
/// TiDB `ErrSyntax` (1149): the parser class's syntax error code, e.g. the
/// `DOUBLE(10)` form rejected under `tidb_enable_strict_double_type_check`.
pub const ERR_SYNTAX: i32 = 1149;
/// TiDB `ErrInvalidGroupFuncUse` (1111): an aggregate/grouping function inside
/// a generated column or expression index.
pub const ERR_INVALID_GROUP_FUNC_USE: i32 = 1111;
/// MySQL `ER_MIX_OF_GROUP_FUNC_AND_FIELDS` (8123): an aggregated query without
/// `GROUP BY` whose SELECT list also names a nonaggregated column.
pub const ERR_MIX_OF_GROUP_FUNC_AND_FIELDS: i32 = 8123;
/// TiDB `ErrDDLSetting` (8246): a failure while switching the DDL owner on or
/// off, e.g. disabling DDL while this is the only TiDB instance.
pub const ERR_DDL_SETTING: i32 = 8246;
/// TiDB `ErrWrongPartitionName` (1567): a partition name that is empty or ends
/// with a space is an incorrect identifier.
pub const ERR_WRONG_PARTITION_NAME: i32 = 1567;
/// TiDB `ErrWrongParamcountToNativeFct` (1582): a builtin function is called
/// with an argument count outside its signature, e.g. `LOWER(a, 2)`.
pub const ERR_WRONG_PARAMCOUNT_TO_NATIVE_FCT: i32 = 1582;
/// MySQL `ER_BLOB_CANT_HAVE_DEFAULT` (1101): a literal default on a
/// `BLOB`/`TEXT`/`JSON` column.
pub const ERR_BLOB_CANT_HAVE_DEFAULT: i32 = 1101;
/// TiDB `ErrCantAggregate2collations` (1267): two operands of a string
/// function have collations that cannot be aggregated.
pub const ERR_CANT_AGGREGATE_2COLLATIONS: i32 = 1267;
/// MySQL `ER_CANNOT_USER` (1396): `ALTER USER …` / account DDL failed for a
/// missing account.
pub const ERR_CANNOT_USER: i32 = 1396;
/// MySQL `ER_UNKNOWN_AUTHID` (3523): `GRANT` names a role/user that does not
/// exist (`Unknown authorization ID`).
pub const ERR_UNKNOWN_AUTHID: i32 = 3523;
/// MySQL `ER_NONEXISTING_GRANT` (1141): `SHOW GRANTS FOR` a missing account.
pub const ERR_NONEXISTING_GRANT: i32 = 1141;
/// TiDB `ErrRoleNotGranted` (3530): `SHOW GRANTS … USING r` where `r` is not
/// granted to the displayed account.
pub const ERR_ROLE_NOT_GRANTED: i32 = 3530;
/// TiDB `ErrIllegalPrivilegeLevel` (3619): a dynamic privilege may only be
/// granted/revoked at the global level (`GRANT BACKUP_ADMIN ON db.*`).
pub const ERR_ILLEGAL_PRIVILEGE_LEVEL: i32 = 3619;
/// MySQL `ER_INVALID_USE_OF_NULL` (1138): adding a PRIMARY KEY over a column
/// that still contains NULL values.
pub const ERR_INVALID_USE_OF_NULL: i32 = 1138;

/// TiDB `ErrInvalidLateralJoin` (3809): an unsupported join form uses LATERAL.
pub const ERR_INVALID_LATERAL_JOIN: i32 = 3809;

/// MySQL `ER_ALTER_OPERATION_NOT_SUPPORTED_REASON` (1846): an `ALTER TABLE`
/// `ALGORITHM` choice is not supported for one of the specified operations.
pub const ERR_ALTER_OPERATION_NOT_SUPPORTED_REASON: i32 = 1846;
