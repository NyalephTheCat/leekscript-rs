package oracle;

import java.io.BufferedReader;
import java.io.FileDescriptor;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.PrintStream;
import java.lang.ref.Reference;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;

import leekscript.common.Error;
import leekscript.compiler.AnalyzeError;
import leekscript.compiler.AnalyzeError.AnalyzeErrorLevel;
import leekscript.compiler.LeekScript;
import leekscript.compiler.LeekScriptException;
import leekscript.compiler.Location;
import leekscript.compiler.Options;
import leekscript.compiler.exceptions.LeekCompilerException;
import leekscript.runner.AI;
import leekscript.runner.LeekRunException;
import tools.jackson.core.JacksonException;
import tools.jackson.databind.JsonNode;
import tools.jackson.databind.json.JsonMapper;
import tools.jackson.databind.node.ArrayNode;
import tools.jackson.databind.node.ObjectNode;

/**
 * Oracle runner: reads JSON Lines requests on stdin, compiles and runs each snippet with the
 * reference LeekScript implementation, writes one JSON line per request on stdout.
 *
 * Request:  {"id": any, "code": str, "version": int = 4, "strict": bool = false,
 *            "max_ops": long = unlimited, "max_ram": long = AI.MAX_RAM, "seed": long = 0,
 *            "timeout_ms": long}
 * Response: {"id", "result", "errors", "warnings", "ops", "ram", "exception",
 *            "exception_params", "logs"} (+ "fatal": true when the process exits after it).
 *
 * Anything the reference implementation prints on stdout is redirected to stderr: stdout carries
 * the protocol only.
 */
public final class OracleRunner {

	private static final JsonMapper JSON = JsonMapper.builder().build();

	/** How long an aborted run may take to stop before the process gives up and exits. */
	private static final long GRACE_MS = 2000;

	/** Exit code when a run cannot be stopped: the driver restarts the process. */
	private static final int EXIT_STUCK = 3;

	private OracleRunner() {}

	public static void main(String[] args) throws IOException {
		long defaultTimeout = 10_000;
		for (int i = 0; i < args.length; i++) {
			if (args[i].equals("--timeout-ms") && i + 1 < args.length) {
				defaultTimeout = Long.parseLong(args[++i]);
			} else {
				System.err.println("usage: OracleRunner [--timeout-ms N] < requests.jsonl");
				System.exit(2);
			}
		}

		var out = new PrintStream(new FileOutputStream(FileDescriptor.out), false, StandardCharsets.UTF_8);
		System.setOut(System.err);

		// Versions not yet public (v5) are open to every owner, as in the official tests
		LeekScript.setUnreleasedAccess(owner -> true);

		ExecutorService executor = newExecutor();
		var in = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.UTF_8));
		String line;
		while ((line = in.readLine()) != null) {
			if (line.isBlank()) continue;
			JsonNode request;
			try {
				request = JSON.readTree(line);
			} catch (JacksonException e) {
				var response = emptyResponse(null);
				response.put("exception", "BAD_REQUEST");
				response.put("message", e.getOriginalMessage());
				emit(out, response);
				continue;
			}
			var run = new Run(request);
			long timeout = request.path("timeout_ms").asLong(defaultTimeout);
			Future<ObjectNode> future = executor.submit(run::execute);
			ObjectNode response;
			boolean stuck = false;
			try {
				response = future.get(timeout, TimeUnit.MILLISECONDS);
			} catch (TimeoutException e) {
				run.abort();
				try {
					response = future.get(GRACE_MS, TimeUnit.MILLISECONDS);
				} catch (TimeoutException | ExecutionException | InterruptedException again) {
					response = emptyResponse(request.get("id"));
					stuck = true;
				}
				response.put("exception", "TIMEOUT");
				response.putNull("result");
			} catch (ExecutionException | InterruptedException e) {
				response = emptyResponse(request.get("id"));
				response.put("exception", "ORACLE_ERROR");
				response.put("message", String.valueOf(e.getCause()));
			}
			if (stuck) response.put("fatal", true);
			emit(out, response);
			if (stuck) {
				out.flush();
				Runtime.getRuntime().halt(EXIT_STUCK);
			}
		}
		executor.shutdownNow();
		out.flush();
		System.exit(0);
	}

	private static ExecutorService newExecutor() {
		return Executors.newSingleThreadExecutor(task -> {
			var thread = new Thread(task, "oracle-run");
			thread.setDaemon(true);
			return thread;
		});
	}

	private static void emit(PrintStream out, ObjectNode response) {
		out.println(JSON.writeValueAsString(response));
		out.flush();
	}

	private static ObjectNode emptyResponse(JsonNode id) {
		var response = JSON.createObjectNode();
		if (id == null) response.putNull("id");
		else response.set("id", id);
		response.putNull("result");
		response.putArray("errors");
		response.putArray("warnings");
		response.putNull("ops");
		response.putNull("ram");
		response.putNull("exception");
		return response;
	}

	/** One request: compile, run, describe. */
	private static final class Run {

		private final JsonNode request;
		private volatile AI ai;
		private volatile boolean aborted;

		Run(JsonNode request) {
			this.request = request;
		}

		/** Asks a running program to stop: its next operation check throws. */
		void abort() {
			aborted = true;
			var current = ai;
			if (current != null) current.maxOperations = 0;
		}

		ObjectNode execute() {
			var response = emptyResponse(request.get("id"));
			var code = request.path("code");
			if (!code.isString()) {
				response.put("exception", "BAD_REQUEST");
				response.put("message", "missing string field `code`");
				return response;
			}
			int version = request.path("version").asInt(LeekScript.LATEST_VERSION);
			boolean strict = request.path("strict").asBoolean(false);
			long maxOperations = request.path("max_ops").asLong(Long.MAX_VALUE);
			long maxRAM = request.path("max_ram").asLong(AI.MAX_RAM);
			// The AI's generator is unseeded upstream (`new Random()`): seed it so that runs
			// drawing random numbers are reproducible and comparable with other implementations
			long seed = request.path("seed").asLong(0);

			// Same options as the official test harness: no disk cache, operations counted
			var options = new Options(version, strict, false, true, null, true);
			var logs = response.putArray("logs");
			AI program = null;
			String javaClass = null;
			try {
				program = LeekScript.compileSnippet(code.asString(), "AI", options);
				ai = program;
				javaClass = program.getFile().getJavaClass();
				if (aborted) program.maxOperations = 0;
				program.init();
				program.staticInit();
				program.resetCounter();
				program.maxOperations = aborted ? 0 : maxOperations;
				program.maxRAM = maxRAM;
				program.getRandom().seed(seed);
				program.getLogs().setStream(logs::add);

				Object value = program.runIA();
				response.put("ops", program.operations());
				response.put("result", program.export(value, new HashSet<>()));
				response.put("ram", program.getUsedRAM() - program.getCodeRAM());
				Reference.reachabilityFence(value);
				diagnostics(response, program.getFile().getErrors(), null);
			} catch (LeekCompilerException e) {
				var file = e.getLocation() != null ? e.getLocation().getFile() : null;
				if (file != null) javaClass = file.getJavaClass();
				diagnostics(response, file != null ? file.getErrors() : List.of(), e);
			} catch (LeekRunException e) {
				response.put("exception", e.getError().name());
				strings(response.putArray("exception_params"), e.getParameters());
				response.put("ops", program.getOperations());
				response.put("ram", program.getUsedRAM() - program.getCodeRAM());
				diagnostics(response, program.getFile().getErrors(), null);
			} catch (LeekScriptException e) {
				response.put("exception", e.getType().name());
				response.put("message", e.getMessage());
			} catch (Throwable e) {
				if (program != null) {
					var error = program.throwableToError(e);
					response.put("exception", error.type.name());
					strings(response.putArray("exception_params"), error.parameters);
					response.put("ops", program.getOperations());
					response.put("ram", program.getUsedRAM() - program.getCodeRAM());
					diagnostics(response, program.getFile().getErrors(), null);
				} else {
					response.put("exception", Error.UNKNOWN_ERROR.name());
					response.put("message", String.valueOf(e));
				}
			} finally {
				loggedErrors(response, logs);
				if (javaClass != null) forgetGeneratedFiles(javaClass);
			}
			return response;
		}
	}

	/**
	 * Fills `errors` and `warnings` from the file's analysis diagnostics, in their order. When
	 * compilation failed, the error it failed on comes first (that is the one the official tests
	 * check), and the copy of it the compiler appends to the list is dropped.
	 */
	private static void diagnostics(ObjectNode response, List<AnalyzeError> list, LeekCompilerException thrown) {
		var errors = (ArrayNode) response.get("errors");
		var warnings = (ArrayNode) response.get("warnings");
		var seen = new ArrayList<String>();
		if (thrown != null) {
			errors.add(diagnostic(thrown.getError(), thrown.getLocation(), thrown.getParameters()));
			seen.add(key(thrown.getError(), thrown.getLocation()));
		}
		for (var d : list) {
			if (d.level == AnalyzeErrorLevel.WARNING) {
				warnings.add(diagnostic(d.error, d.location, d.parameters));
				continue;
			}
			var k = key(d.error, d.location);
			if (seen.contains(k)) continue;
			seen.add(k);
			errors.add(diagnostic(d.error, d.location, d.parameters));
		}
	}

	/** Names of the errors the program logged at run time (system logs carry the error's ordinal). */
	private static void loggedErrors(ObjectNode response, ArrayNode logs) {
		var names = response.putArray("logged_errors");
		var errors = Error.values();
		for (var log : logs) {
			if (log.size() > 3 && log.get(1).asInt() >= leekscript.AILog.SSTANDARD && log.get(3).isNumber()) {
				int key = log.get(3).asInt();
				names.add(key >= 0 && key < errors.length ? errors[key].name() : String.valueOf(key));
			}
		}
	}

	private static String key(Error error, Location location) {
		if (location == null) return error.name();
		return error.name() + "@" + location.getStartLine() + ":" + location.getStartColumn() + "-"
			+ location.getEndLine() + ":" + location.getEndColumn();
	}

	private static ObjectNode diagnostic(Error error, Location location, Object[] parameters) {
		var node = JSON.createObjectNode();
		node.put("code", error.name());
		if (location != null) {
			node.put("line", location.getStartLine());
			node.put("column", location.getStartColumn());
			node.put("end_line", location.getEndLine());
			node.put("end_column", location.getEndColumn());
		}
		strings(node.putArray("params"), parameters);
		return node;
	}

	private static void strings(ArrayNode array, Object[] values) {
		if (values == null) return;
		for (var v : values) array.add(String.valueOf(v));
	}

	/** The compiler writes the generated Java and line maps under ./ai; drop this program's. */
	private static void forgetGeneratedFiles(String javaClass) {
		var prefix = javaClass + ".";
		try (var entries = Files.list(Path.of("ai"))) {
			for (var p : (Iterable<Path>) entries::iterator) {
				if (p.getFileName().toString().startsWith(prefix)) Files.deleteIfExists(p);
			}
		} catch (IOException e) {
			// best effort
		}
	}
}
