-- Preserve every invocation and its payload; change only the retired Analyzer-R module ID.
UPDATE invocations SET module = 'analysis-r' WHERE module = 'analysis';
