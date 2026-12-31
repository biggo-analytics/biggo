source("bindings/R/biggo.R")
code <- 'write_csv(read_csv<{ city: string, n: int }>("-") |> derive(double = n * 2), "-")'
data <- data.frame(city = c("กรุงเทพ,ไทย", 'A"B'), n = c(3, 7))
rows <- biggo_transform(code, data)
stopifnot(identical(rows$double, c("6", "14")), identical(rows$city, data$city))
stopifnot(identical(biggo_run("print(args()[0])", args = "an argument"), "an argument"))
stopifnot(inherits(try(biggo_run("print(unknown_variable)"), silent = TRUE), "try-error"))

for (bad in c("a,b\\n1", "a,b\\n1,2,3", "a,a\\n1,2")) {
  code <- paste0('print("', bad, '")')
  stopifnot(inherits(try(biggo_transform(code, data), silent = TRUE), "try-error"))
}
multiline <- data.frame(city = c("a\nb", "=1+1"), n = c(1, 2))
identity_csv <- 'write_csv(read_csv<{ city: string, n: int }>("-"), "-")'
stopifnot(identical(biggo_transform(identity_csv, multiline)$city, multiline$city))
