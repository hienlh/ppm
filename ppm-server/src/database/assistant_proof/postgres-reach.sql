SELECT pg_catalog.set_config('search_path', 'pg_catalog', true), pg_catalog.set_config('statement_timeout', '5000', true);
WITH RECURSIVE
names AS (SELECT json_array_elements_text(convert_from(decode('@@NAMES@@', 'hex'), 'UTF8')::json) AS name),
sys AS (SELECT oid FROM pg_catalog.pg_namespace WHERE nspname IN ('pg_catalog', 'information_schema')),
pure AS (
  SELECT p.oid FROM pg_catalog.pg_proc p
  WHERE p.provolatile = 'i' AND p.pronamespace IN (SELECT oid FROM sys)
    AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_aggregate a WHERE a.aggfnoid = p.oid)
),
reached(oid) AS (
  SELECT c.oid FROM pg_catalog.pg_class c
  WHERE c.relname IN (SELECT name FROM names) AND c.relnamespace NOT IN (SELECT oid FROM sys)
  UNION
  SELECT c.oid FROM reached r
  CROSS JOIN LATERAL (
    SELECT d.refobjid AS oid FROM pg_catalog.pg_rewrite w
    JOIN pg_catalog.pg_depend d ON d.classid = 'pg_catalog.pg_rewrite'::regclass AND d.objid = w.oid AND d.refclassid = 'pg_catalog.pg_class'::regclass
    WHERE w.ev_class = r.oid AND EXISTS (SELECT 1 FROM pg_catalog.pg_class v WHERE v.oid = r.oid AND v.relkind = 'v')
    UNION ALL
    SELECT d.refobjid FROM pg_catalog.pg_policy p
    JOIN pg_catalog.pg_depend d ON d.classid = 'pg_catalog.pg_policy'::regclass AND d.objid = p.oid AND d.refclassid = 'pg_catalog.pg_class'::regclass
    WHERE p.polrelid = r.oid
    UNION ALL
    SELECT i.inhrelid FROM pg_catalog.pg_inherits i WHERE i.inhparent = r.oid
  ) n
  JOIN pg_catalog.pg_class c ON c.oid = n.oid
  WHERE c.relnamespace NOT IN (SELECT oid FROM sys)
),
cast_types AS (
  SELECT t.oid, t.typname FROM pg_catalog.pg_cast k
  JOIN pg_catalog.pg_type t ON t.oid IN (k.castsource, k.casttarget)
  WHERE k.castfunc <> 0 AND k.castfunc NOT IN (SELECT oid FROM pure) AND t.typnamespace NOT IN (SELECT oid FROM sys)
),
read_roots(oid, why) AS (
  SELECT t.oid, 'io' FROM pg_catalog.pg_type t
  WHERE t.typnamespace NOT IN (SELECT oid FROM sys) AND EXISTS (SELECT 1 FROM pg_catalog.pg_proc p
    WHERE p.oid IN (t.typinput::oid, t.typoutput::oid, t.typreceive::oid, t.typsend::oid) AND p.pronamespace NOT IN (SELECT oid FROM sys))
  UNION ALL
  SELECT r.rngtypid, 'io' FROM pg_catalog.pg_range r
  WHERE EXISTS (SELECT 1 FROM pg_catalog.pg_proc p WHERE p.oid IN (r.rngcanonical::oid, r.rngsubdiff::oid) AND p.pronamespace NOT IN (SELECT oid FROM sys))
  UNION ALL
  SELECT oid, 'cast' FROM cast_types
),
user_ops AS (
  SELECT o.oid, o.oprname, o.oprkind, o.oprleft, o.oprright FROM pg_catalog.pg_operator o
  WHERE o.oprnamespace NOT IN (SELECT oid FROM sys) AND o.oprcode::oid NOT IN (SELECT oid FROM pure)
),
sides(op, pos, oid) AS (
  SELECT oid, 'l'::text, oprleft FROM user_ops WHERE oprleft <> 0
  UNION ALL
  SELECT oid, 'r'::text, oprright FROM user_ops WHERE oprright <> 0
),
side_up(op, pos, oid) AS (
  SELECT op, pos, oid FROM sides
  UNION
  SELECT u.op, u.pos, t.typbasetype FROM side_up u JOIN pg_catalog.pg_type t ON t.oid = u.oid WHERE t.typtype = 'd'
),
side_src(op, pos, oid) AS (
  SELECT op, pos, oid FROM side_up
  UNION
  SELECT u.op, u.pos, k.castsource FROM side_up u JOIN pg_catalog.pg_cast k ON k.casttarget = u.oid AND k.castcontext = 'i'
),
side_any AS (
  SELECT DISTINCT s.op, s.pos FROM side_src s JOIN pg_catalog.pg_type t ON t.oid = s.oid
  WHERE t.typnamespace IN (SELECT oid FROM sys) OR t.typtype = 'p'
),
wraps(inner_type, outer_type) AS (
  SELECT typbasetype, oid FROM pg_catalog.pg_type WHERE typtype = 'd'
  UNION ALL
  SELECT typelem, oid FROM pg_catalog.pg_type WHERE typcategory = 'A' AND typelem <> 0
  UNION ALL
  SELECT rngsubtype, rngtypid FROM pg_catalog.pg_range
  UNION ALL
  SELECT rngtypid, (to_jsonb(r.*) ->> 'rngmultitypid')::oid FROM pg_catalog.pg_range r WHERE (to_jsonb(r.*) ->> 'rngmultitypid') IS NOT NULL
),
down(root, oid) AS (
  SELECT oid, oid FROM read_roots
  UNION
  SELECT s.oid, s.oid FROM side_src s WHERE (s.op, s.pos) NOT IN (SELECT op, pos FROM side_any)
  UNION
  SELECT d.root, w.outer_type FROM down d JOIN wraps w ON w.inner_type = d.oid
),
-- Joined once rather than looked up per operator: a correlated subquery over these recursive
-- CTEs re-ran them for every operator, 1.3 s against 50 ms on a database with citext.
operand_types(op, pos, side) AS (
  SELECT op, pos, to_json('any'::text) FROM side_any
  UNION ALL
  SELECT s.op, s.pos, json_agg(DISTINCT d.oid::text) FROM side_src s JOIN down d ON d.root = s.oid
  WHERE (s.op, s.pos) NOT IN (SELECT op, pos FROM side_any) GROUP BY s.op, s.pos
)
SELECT json_build_object(
  'views', (SELECT json_agg(json_build_array(s.nspname, c.relname, pg_get_viewdef(c.oid)))
    FROM reached r JOIN pg_catalog.pg_class c ON c.oid = r.oid JOIN pg_catalog.pg_namespace s ON s.oid = c.relnamespace
    WHERE c.relkind = 'v'),
  'policies', (SELECT json_agg(json_build_array(c.relname, p.polname, pg_get_expr(p.polqual, p.polrelid)))
    FROM reached r JOIN pg_catalog.pg_class c ON c.oid = r.oid JOIN pg_catalog.pg_policy p ON p.polrelid = c.oid
    WHERE c.relrowsecurity AND p.polqual IS NOT NULL AND p.polcmd IN ('r', '*')),
  'generated', (SELECT json_agg(json_build_array(c.relname, a.attname, pg_get_expr(ad.adbin, ad.adrelid)))
    FROM reached r JOIN pg_catalog.pg_class c ON c.oid = r.oid
    JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
    JOIN pg_catalog.pg_attrdef ad ON ad.adrelid = a.attrelid AND ad.adnum = a.attnum
    WHERE (to_jsonb(a.*) ->> 'attgenerated') = 'v'),
  'domains', (SELECT json_agg(json_build_array(t.typname, x.checks))
    FROM pg_catalog.pg_type t
    CROSS JOIN LATERAL (
      WITH RECURSIVE chain(oid) AS (
        SELECT t.oid
        UNION
        SELECT b.typbasetype FROM chain JOIN pg_catalog.pg_type b ON b.oid = chain.oid WHERE b.typtype = 'd'
      )
      SELECT json_agg(pg_get_expr(k.conbin, 0)) AS checks
      FROM chain JOIN pg_catalog.pg_constraint k ON k.contypid = chain.oid
      WHERE k.contype = 'c' AND k.connamespace NOT IN (SELECT oid FROM sys)
    ) x
    WHERE t.typtype = 'd' AND t.typnamespace NOT IN (SELECT oid FROM sys) AND x.checks IS NOT NULL),
  'shadowed', (SELECT json_agg(DISTINCT p.proname) FROM pg_catalog.pg_proc p
    WHERE p.proname IN (SELECT name FROM names) AND p.pronamespace NOT IN (SELECT oid FROM sys)),
  'types', (SELECT json_agg(json_build_array(x.oid::text, t.typname, pg_catalog.format_type(x.oid, NULL), x.why))
    FROM (SELECT d.oid, COALESCE(max(rr.why), '') AS why FROM down d LEFT JOIN read_roots rr ON rr.oid = d.root GROUP BY d.oid) x
    JOIN pg_catalog.pg_type t ON t.oid = x.oid),
  'columns', (SELECT json_agg(json_build_array(c.relname, a.attname, a.atttypid::text, t.typtype = 'c'))
    FROM reached r JOIN pg_catalog.pg_class c ON c.oid = r.oid
    JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
    JOIN pg_catalog.pg_type t ON t.oid = a.atttypid
    WHERE a.atttypid IN (SELECT oid FROM down) OR (t.typtype = 'c' AND t.typnamespace NOT IN (SELECT oid FROM sys))),
  'operators', (SELECT json_agg(json_build_array(o.oprname, o.oprkind::text, l.side, r.side,
      EXISTS (SELECT 1 FROM pg_catalog.pg_operator s
        WHERE s.oprname = o.oprname AND s.oprkind = o.oprkind AND s.oprnamespace IN (SELECT oid FROM sys)
          AND s.oprright = 'pg_catalog.text'::pg_catalog.regtype AND (o.oprkind <> 'b' OR s.oprleft = 'pg_catalog.text'::pg_catalog.regtype)),
      EXISTS (SELECT 1 FROM pg_catalog.pg_amop am
        JOIN pg_catalog.pg_opclass oc ON oc.opcfamily = am.amopfamily AND oc.opcdefault
        JOIN pg_catalog.pg_am m ON m.oid = am.amopmethod
        WHERE am.amopopr = o.oid AND m.amname IN ('btree', 'hash'))))
    FROM user_ops o
    LEFT JOIN operand_types l ON l.op = o.oid AND l.pos = 'l'
    LEFT JOIN operand_types r ON r.op = o.oid AND r.pos = 'r')
)::text AS reach