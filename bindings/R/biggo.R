# Run trusted Biggo source. A supplied data frame becomes CSV on standard input.
biggo_run <- function(source, data = NULL, args = character(),
                      executable = Sys.getenv("BIGGO_BIN", "biggo")) {
  stopifnot(is.character(source), length(source) == 1L)
  files <- vapply(c("in", "out", "err"), tempfile, character(1))
  on.exit(unlink(files), add = TRUE)
  if (is.null(data)) {
    file.create(files[["in"]])
  } else {
    stopifnot(is.data.frame(data), ncol(data) > 0L, !anyNA(names(data)),
              all(nzchar(names(data))), !anyDuplicated(names(data)))
    write.csv(data, files[["in"]], row.names = FALSE, na = "", fileEncoding = "UTF-8")
  }
  status <- system2(executable, c("run", "-e", shQuote(c(source, args))),
                    stdin = files[["in"]], stdout = files[["out"]], stderr = files[["err"]])
  if (status != 0L) {
    stop(paste(readLines(files[["err"]], encoding = "UTF-8", warn = FALSE), collapse = "\n"),
         call. = FALSE)
  }
  readLines(files[["out"]], encoding = "UTF-8", warn = FALSE)
}

biggo_transform <- function(source, data, ...) {
  text <- biggo_run(source, data, ...)
  # read.csv otherwise pads short rows and treats extra values as row names.
  input <- textConnection(text)
  on.exit(close(input), add = TRUE)
  widths <- count.fields(input, sep = ",", quote = '"', comment.char = "")
  widths <- widths[!is.na(widths)]  # An unfinished multiline field spans lines.
  if (!length(widths) || any(widths != widths[1L])) stop("inconsistent CSV output width")
  rows <- read.csv(text = paste(text, collapse = "\n"), check.names = FALSE, fill = FALSE,
                   stringsAsFactors = FALSE, colClasses = "character", na.strings = character())
  if (anyDuplicated(names(rows)) || any(!nzchar(names(rows)))) stop("invalid CSV header")
  rows
}
